//! Asking omni-me a question and reading the answer.
//!
//! Nothing waits on a model: asking appends an event, and the answer arrives through sync, hence
//! the poll. "Unanswered" is not an error, and a question survives the app closing.

use dioxus::prelude::*;

use crate::Tab;
use crate::bridge;
use crate::components::nav::{ALL_TABS, tab_label};
use crate::components::people_questions::PeopleQuestionsView;
use crate::components::primitives::{
    Banner, BannerKind, Button, ButtonSize, ButtonVariant, Card, PageHeader,
};
use crate::components::proposal_card::ProposalCard;
use crate::types::{
    ActionRecord, AssistantMessage, AssistantProposal, AssistantThread, AssistantThreadView, Belief,
};

/// How often to nudge sync while a question is outstanding.
///
/// Only while outstanding. The agent polls every 3s because it is on
/// mains power beside the server; a phone doing that continuously would be
/// spending radio for nothing. Between questions this screen is silent and the
/// ordinary background pull carries answers in.
const POLL_MS: i32 = 3000;

/// When to stop reassuring and start explaining.
///
/// A cold answer measured 6.6s end to end, so ~14× that is not a slow answer —
/// it means the agent is not running, or the phone cannot reach the server.
/// Saying so beats a spinner that never resolves.
const OFFLINE_HINT_MS: i64 = 90_000;

#[derive(Clone, PartialEq)]
enum View {
    /// The list of conversations.
    Threads,
    /// One conversation, by id.
    Thread(String),
    /// Everything the assistant has offered to do, across every conversation.
    Inbox,
    /// What it believes about the user, and the evidence behind each one.
    Memory,
    /// What it is allowed to do without asking.
    Permissions,
    /// Today's people questions (ruling 104).
    People,
}

#[component]
pub fn AssistantPage() -> Element {
    // A tap elsewhere asking about something (`NavIntent::Chat`). Read at mount, not in an
    // effect, so the first frame is already the thread it names.
    let mut nav_intent = crate::use_nav_intent();
    let seed = use_hook(move || match nav_intent.peek().clone() {
        Some(crate::NavIntent::Chat { thread_id, draft }) => Some((thread_id, draft)),
        _ => None,
    });
    use_effect(move || {
        if matches!(*nav_intent.peek(), Some(crate::NavIntent::Chat { .. })) {
            nav_intent.set(None);
        }
    });
    let mut view = use_signal(|| match &seed {
        Some((Some(id), _)) => View::Thread(id.clone()),
        _ => View::Threads,
    });
    // For the first composer only: cleared on any move, so backing out does not refill it.
    let mut draft = use_signal(|| seed.map(|(_, d)| d).unwrap_or_default());
    let mut go = move |v: View| {
        draft.set(String::new());
        view.set(v);
    };

    // Hardware/gesture-back (#372): an open thread is one level deep.
    crate::use_page_back(
        move || match *view.read() {
            View::Threads => 0,
            View::Thread(_) | View::Inbox | View::Memory | View::Permissions | View::People => 1,
        },
        move || go(View::Threads),
    );

    let current = view.read().clone();
    let draft = draft.peek().clone();
    match current {
        View::Threads => rsx! {
            ThreadList {
                draft,
                on_open: move |id: String| go(View::Thread(id)),
                on_open_inbox: move |_| go(View::Inbox),
                on_open_memory: move |_| go(View::Memory),
                on_open_permissions: move |_| go(View::Permissions),
                on_open_people: move |_| go(View::People),
            }
        },
        View::People => rsx! {
            PeopleQuestionsView { on_back: move |_| go(View::Threads) }
        },
        View::Thread(id) => rsx! {
            ThreadDetail {
                thread_id: id,
                draft,
                on_back: move |_| go(View::Threads),
            }
        },
        View::Inbox => rsx! {
            ProposalInbox { on_back: move |_| go(View::Threads) }
        },
        View::Memory => rsx! {
            MemoryView { on_back: move |_| go(View::Threads) }
        },
        View::Permissions => rsx! {
            PermissionsView { on_back: move |_| go(View::Threads) }
        },
    }
}

/// The conversation list, plus the composer that starts a new one.
#[component]
fn ThreadList(
    #[props(default)] draft: String,
    on_open: EventHandler<String>,
    on_open_inbox: EventHandler<()>,
    on_open_memory: EventHandler<()>,
    on_open_permissions: EventHandler<()>,
    on_open_people: EventHandler<()>,
) -> Element {
    let mut threads = use_signal(Vec::<AssistantThread>::new);
    // Code-built, so the row shows with the assistant down. A device without People errors,
    // and the row stays hidden.
    let mut people_open = use_signal(|| 0usize);
    let mut waiting = use_signal(Vec::<AssistantProposal>::new);
    let mut error_msg = use_signal(|| None::<String>);
    let mut loaded = use_signal(|| false);
    let mut refresh = use_signal(|| 0u32);
    let mut show_archived = use_signal(|| false);

    // Refetched on entry and on every inbound sync, never fetched once at
    // boot. A thread answered on another device — or a whole backfill — arrives
    // in a later pull, and a fetch-once provider would never show it. The same
    // goes doubly for proposals: they are authored by the agent, on another
    // machine, and reach this device only through a pull.
    let sync_epoch = crate::sync_refresh::use_sync_epoch();
    use_effect(move || {
        let _ = sync_epoch.read(); // subscribe: re-run on inbound sync
        let _ = refresh.read(); // and after an archive or delete here
        spawn(async move {
            match bridge::invoke_list_assistant_threads().await {
                Ok(list) => {
                    threads.set(list);
                    error_msg.set(None);
                }
                Err(e) => error_msg.set(Some(e)),
            }
            // A failure here does not blank the screen: the conversation list is
            // still usable without the inbox count.
            if let Ok(list) = bridge::invoke_list_assistant_proposals().await {
                waiting.set(list);
            }
            people_open.set(
                bridge::invoke_people_questions()
                    .await
                    .map_or(0, |q| q.open),
            );
            loaded.set(true);
        });
    });

    let waiting_count = waiting.read().len();
    let (archived, active): (Vec<AssistantThread>, Vec<AssistantThread>) =
        threads.read().iter().cloned().partition(|t| t.archived);
    let archive = move |id: String, on: bool| {
        spawn(async move {
            match bridge::invoke_archive_assistant_thread(&id, on).await {
                Ok(()) => refresh += 1,
                Err(e) => error_msg.set(Some(e)),
            }
        });
    };
    let delete = move |id: String| {
        spawn(async move {
            match bridge::invoke_delete_assistant_thread(&id).await {
                Ok(()) => refresh += 1,
                Err(e) => error_msg.set(Some(e)),
            }
        });
    };

    let waiting_text = if waiting_count == 1 {
        "1 suggestion waiting for you".to_string()
    } else {
        format!("{waiting_count} suggestions waiting for you")
    };

    // No horizontal padding of its own: the app shell already pads every page,
    // and adding more here is what made this screen narrower than the others.
    rsx! {
        div { class: "flex flex-col min-h-full",
            div { class: "flex-1 space-y-3",
                PageHeader {
                    title: "Assistant".to_string(),
                    subtitle: "Ask about anything you have written.".to_string(),
                    class: "mb-1".to_string(),
                }

                if let Some(e) = error_msg.read().clone() {
                    Banner { kind: BannerKind::Error, "{e}" }
                }

                if waiting_count > 0 {
                    NoticeRow {
                        text: waiting_text,
                        action: "Review".to_string(),
                        accent: true,
                        on_open: move |_| on_open_inbox.call(()),
                    }
                }

                if *people_open.read() > 0 {
                    NoticeRow {
                        text: match *people_open.read() {
                            1 => "1 people question".to_string(),
                            n => format!("{n} people questions"),
                        },
                        action: "Answer".to_string(),
                        accent: true,
                        on_open: move |_| on_open_people.call(()),
                    }
                }

                ApprovalsElsewhere {}

                div { class: "grid grid-cols-2 gap-2",
                    Card {
                        class: "text-sm text-obsidian-text",
                        onclick: move |_| on_open_memory.call(()),
                        "What it believes about you"
                    }
                    Card {
                        class: "text-sm text-obsidian-text",
                        onclick: move |_| on_open_permissions.call(()),
                        "What it may do without asking"
                    }
                }

                if *loaded.read() && threads.read().is_empty() {
                    div { class: "text-obsidian-text-muted text-sm py-8 text-center",
                        p { "No conversations yet." }
                        p { class: "mt-2 text-xs",
                            "Answers come from the assistant running on your server, so they can take a moment — and they arrive even if you close the app."
                        }
                    }
                }
                if !active.is_empty() {
                    h2 { class: "pt-2 text-xs font-semibold uppercase tracking-wide text-obsidian-text-muted",
                        "Conversations"
                    }
                }
                div { class: "space-y-2",
                    for thread in active {
                        ThreadRow {
                            key: "{thread.thread_id}",
                            thread: thread.clone(),
                            on_open: move |_| on_open.call(thread.thread_id.clone()),
                            on_archive: move |(id, on)| archive(id, on),
                            on_delete: delete,
                        }
                    }
                }
                if !archived.is_empty() {
                    Button {
                        variant: ButtonVariant::Ghost,
                        size: ButtonSize::Sm,
                        onclick: move |_| show_archived.toggle(),
                        if *show_archived.read() { "Hide archived" } else { "Archived ({archived.len()})" }
                    }
                    if *show_archived.read() {
                        div { class: "space-y-2",
                            for thread in archived {
                                ThreadRow {
                                    key: "{thread.thread_id}",
                                    thread: thread.clone(),
                                    on_open: move |_| on_open.call(thread.thread_id.clone()),
                                    on_archive: move |(id, on)| archive(id, on),
                                    on_delete: delete,
                                }
                            }
                        }
                    }
                }
            }

            Composer {
                placeholder: "Ask a question…".to_string(),
                initial: draft,
                on_send: move |text: String| {
                    spawn(async move {
                        match bridge::invoke_ask_assistant(&text, None).await {
                            Ok(asked) => on_open.call(asked.thread_id),
                            Err(e) => error_msg.set(Some(e)),
                        }
                    });
                },
            }
        }
    }
}

/// A queue waiting somewhere, as one tappable row. Shared by the suggestions
/// row and the other tabs' queues so the two cannot drift apart in look.
#[component]
fn NoticeRow(
    text: String,
    action: String,
    #[props(default = false)] accent: bool,
    on_open: EventHandler<()>,
) -> Element {
    let tone = if accent {
        "bg-obsidian-accent/10 border-obsidian-accent/30"
    } else {
        "bg-obsidian-surface border-obsidian-border/10"
    };
    rsx! {
        button {
            r#type: "button",
            class: "w-full text-left px-4 py-3 rounded-card border {tone} flex items-center justify-between gap-3 hover:bg-obsidian-border/5",
            onclick: move |_| on_open.call(()),
            span { class: "text-sm text-obsidian-text", "{text}" }
            span { class: "text-xs font-semibold text-obsidian-accent shrink-0", "{action}" }
        }
    }
}

/// Where a "N items waiting" row lands inside its tab. A tab that grows a review queue must be
/// added here: `None` lands at the root, silently.
fn intent_for(tab: Tab) -> Option<crate::NavIntent> {
    match tab {
        Tab::Finances => Some(crate::NavIntent::FinancesReview),
        Tab::Archive => Some(crate::NavIntent::ArchiveUnverified),
        _ => None,
    }
}

/// Queues waiting on another tab, each with a tap there: someone who only opens the assistant
/// never sees the nav badges. Excludes the assistant's own inbox, which the banner shows, and
/// renders nothing when nothing waits.
#[component]
fn ApprovalsElsewhere() -> Element {
    let approvals = crate::approvals::use_pending_approvals();

    let mut rows: Vec<(Tab, usize)> = approvals
        .iter()
        .filter_map(|entry| {
            let tab = crate::approvals::tab_of(&entry.reviewed_at)?;
            (tab != Tab::Assistant).then_some((tab, entry.count))
        })
        .collect();
    // Stable order regardless of the order core happened to count them in, so a
    // refresh does not reshuffle rows under a finger already reaching for one.
    rows.sort_by_key(|(tab, _)| ALL_TABS.iter().position(|t| t == tab).unwrap_or(usize::MAX));

    // A demo shows one page, so a row pointing at another tab would lead nowhere.
    if rows.is_empty() || cfg!(feature = "demo") {
        return rsx! {};
    }

    rsx! {
        div { class: "space-y-2",
            for (tab, count) in rows {
                NoticeRow {
                    key: "{tab_label(tab)}",
                    text: if count == 1 {
                        format!("1 item waiting in {}", tab_label(tab))
                    } else {
                        format!("{count} items waiting in {}", tab_label(tab))
                    },
                    action: "Open".to_string(),
                    on_open: move |_| crate::request_nav(crate::NavTarget { tab, intent: intent_for(tab) }),
                }
            }
        }
    }
}

#[component]
fn ThreadRow(
    thread: AssistantThread,
    on_open: EventHandler<()>,
    on_archive: EventHandler<(String, bool)>,
    on_delete: EventHandler<String>,
) -> Element {
    let mut confirm_delete = use_signal(|| false);
    let title = thread
        .title
        .clone()
        .unwrap_or_else(|| "Untitled conversation".to_string());
    let (id_a, id_d) = (thread.thread_id.clone(), thread.thread_id.clone());
    let archived = thread.archived;
    let action = "shrink-0 text-xs px-3 py-2 rounded-md text-obsidian-text-muted hover:text-obsidian-text hover:bg-obsidian-border/5";
    // A card like every other list in the app; the title gets two lines rather
    // than one, because an auto-titled conversation is the question itself.
    rsx! {
        div { class: "bg-obsidian-surface border border-obsidian-border/10 rounded-card shadow-card",
            button {
                r#type: "button",
                class: "w-full text-left px-4 pt-3 pb-1",
                onclick: move |_| on_open.call(()),
                div { class: "text-obsidian-text text-sm font-medium line-clamp-2 break-words",
                    "{crate::money::text(&title)}"
                }
            }
            div { class: "flex items-center gap-1 pl-4 pr-2 pb-1",
                div { class: "flex-1 text-obsidian-text-muted text-xs",
                    "{thread.message_count} message"
                    if thread.message_count != 1 { "s" }
                }
                button {
                    class: action,
                    onclick: move |_| on_archive.call((id_a.clone(), !archived)),
                    if archived { "Restore" } else { "Archive" }
                }
                // Two taps: a delete is permanent and the row is easy to brush.
                button {
                    class: if *confirm_delete.read() { "shrink-0 text-xs px-3 py-2 rounded-md text-red-300 font-medium" } else { action },
                    onclick: move |_| {
                        if *confirm_delete.read() {
                            on_delete.call(id_d.clone());
                        } else {
                            confirm_delete.set(true);
                        }
                    },
                    if *confirm_delete.read() { "Delete?" } else { "Delete" }
                }
            }
        }
    }
}

/// Everything the assistant has offered to do, across every conversation.
///
/// A screen of its own rather than only cards inside threads, because a proposal
/// made on a conversation the user has scrolled past is one they would never
/// find — and the assistant's whole permission model rests on them seeing what it
/// wants to do.
#[component]
fn ProposalInbox(on_back: EventHandler<()>) -> Element {
    let mut proposals = use_signal(Vec::<AssistantProposal>::new);
    let mut error_msg = use_signal(|| None::<String>);
    let mut loaded = use_signal(|| false);

    let sync_epoch = crate::sync_refresh::use_sync_epoch();
    use_effect(move || {
        let _ = sync_epoch.read();
        spawn(async move {
            match bridge::invoke_list_assistant_proposals().await {
                Ok(list) => {
                    proposals.set(list);
                    error_msg.set(None);
                }
                Err(e) => error_msg.set(Some(e)),
            }
            loaded.set(true);
        });
    });

    let reload = move || {
        spawn(async move {
            if let Ok(list) = bridge::invoke_list_assistant_proposals().await {
                proposals.set(list);
            }
        });
    };

    rsx! {
        div { class: "flex flex-col min-h-full",
            div { class: "sticky -top-4 md:-top-6 z-10 bg-obsidian-bg flex items-center gap-2 px-3 py-2 border-b border-obsidian-border/10",
                Button {
                    variant: ButtonVariant::Ghost,
                    size: ButtonSize::Sm,
                    onclick: move |_| on_back.call(()),
                    "Back"
                }
                span { class: "text-obsidian-text text-sm font-medium", "Suggestions" }
            }

            if let Some(e) = error_msg.read().clone() {
                Banner { kind: BannerKind::Error, "{e}" }
            }

            div { class: "flex-1 py-3 flex flex-col gap-3",
                if *loaded.read() && proposals.read().is_empty() {
                    div { class: "text-obsidian-text-muted text-sm py-8 text-center",
                        p { "Nothing waiting." }
                        p { class: "mt-2 text-xs",
                            "The assistant cannot change anything on its own. When it wants to, it asks here first."
                        }
                    }
                }
                for proposal in proposals.read().iter().cloned() {
                    ProposalCard {
                        key: "{proposal.proposal_id}",
                        proposal,
                        on_decided: move |_| reload(),
                    }
                }
            }
        }
    }
}

/// What the assistant believes about the user, and what it drew each from.
///
/// Retired beliefs are one toggle away rather than gone. The published
/// contract's mitigation for a system that accumulates opinions is that the whole
/// set is *auditable*, and a view that hides what was retired supports
/// inspection, not audit — you could never ask "what did it used to think?".
#[component]
fn MemoryView(on_back: EventHandler<()>) -> Element {
    let mut beliefs = use_signal(Vec::<Belief>::new);
    let mut show_retired = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut loaded = use_signal(|| false);

    let sync_epoch = crate::sync_refresh::use_sync_epoch();
    use_effect(move || {
        let _ = sync_epoch.read();
        let retired = *show_retired.read();
        spawn(async move {
            match bridge::invoke_list_beliefs(retired).await {
                Ok(list) => {
                    beliefs.set(list);
                    error_msg.set(None);
                }
                Err(e) => error_msg.set(Some(e)),
            }
            loaded.set(true);
        });
    });

    let snapshot = beliefs.read().clone();
    let retired_on = *show_retired.read();

    rsx! {
        div { class: "flex flex-col min-h-full",
            div { class: "sticky -top-4 md:-top-6 z-10 bg-obsidian-bg flex items-center gap-2 px-3 py-2 border-b border-obsidian-border/10",
                Button {
                    variant: ButtonVariant::Ghost,
                    size: ButtonSize::Sm,
                    onclick: move |_| on_back.call(()),
                    "Back"
                }
                span { class: "text-obsidian-text text-sm font-medium", "What it believes" }
            }

            if let Some(e) = error_msg.read().clone() {
                Banner { kind: BannerKind::Error, "{e}" }
            }

            div { class: "pt-3",
                button {
                    class: "text-obsidian-text-muted text-xs underline cursor-pointer bg-transparent border-0 p-0",
                    onclick: move |_| show_retired.toggle(),
                    if retired_on { "Hide retired" } else { "Show retired" }
                }
            }

            div { class: "flex-1 py-3 flex flex-col gap-3",
                if *loaded.read() && snapshot.is_empty() {
                    div { class: "text-obsidian-text-muted text-sm py-8 text-center",
                        p { "It has not concluded anything about you." }
                        p { class: "mt-2 text-xs",
                            "It only draws a conclusion when you ask it to, and you have to accept each one before it is kept."
                        }
                    }
                }
                for belief in snapshot.iter().cloned() {
                    BeliefCard { key: "{belief.belief_id}", belief }
                }
            }
        }
    }
}

#[component]
fn BeliefCard(belief: Belief) -> Element {
    let titles = crate::citations::use_citation_titles(
        belief
            .evidence
            .iter()
            .map(|c| (c.kind.clone(), c.id.clone()))
            .collect(),
    );
    let live = belief.is_live();
    let card = if live {
        "rounded-md border border-obsidian-border/20 bg-obsidian-sidebar px-3 py-3 flex flex-col gap-2"
    } else {
        "rounded-md border border-obsidian-border/10 bg-obsidian-sidebar/50 px-3 py-3 flex flex-col gap-2 opacity-60"
    };

    rsx! {
        div { class: "{card}",
            div { class: "text-obsidian-text text-sm", "{crate::money::text(&belief.statement)}" }

            div { class: "flex flex-wrap items-center gap-2 text-xs text-obsidian-text-muted",
                span { "{belief.confidence_label()}" }
                if let Some(review) = belief.review_after.clone() {
                    span { "· review after {review}" }
                }
                if !live {
                    span { class: "text-obsidian-text-muted", "· retired" }
                }
            }

            // Said out loud when absent. A conclusion with nothing behind it
            // is the one most worth noticing, and a card that simply omits the
            // evidence row reads identically to one that has evidence off-screen.
            if belief.evidence.is_empty() {
                div { class: "text-obsidian-text-muted text-xs italic",
                    "Drawn without opening any record."
                }
            } else {
                div { class: "flex flex-wrap gap-1 items-center",
                    span { class: "text-obsidian-text-muted text-xs", "From:" }
                    for cite in belief.evidence.iter() {
                        crate::citations::CitationChip {
                            key: "{cite.kind}-{cite.id}",
                            kind: cite.kind.clone(),
                            id: cite.id.clone(),
                            label: crate::money::text(&crate::citations::chip_label(&titles, &cite.kind, &cite.id, cite.title.as_ref())),
                            named: titles.contains_key(&(cite.kind.clone(), cite.id.clone())),
                        }
                    }
                }
            }

            if let Some(reason) = belief.superseded_reason.clone() {
                div { class: "text-obsidian-text-muted text-xs italic", "Retired: {reason}" }
            }
        }
    }
}

/// What the assistant may do without asking, and the record behind each choice.
///
/// The evidence is shown beside the toggle, not on a separate screen. The
/// whole argument for granting anything is the approval record, and a permission
/// switch with no record next to it is a guess wearing a control.
#[component]
fn PermissionsView(on_back: EventHandler<()>) -> Element {
    let mut records = use_signal(Vec::<ActionRecord>::new);
    let mut error_msg = use_signal(|| None::<String>);
    let mut loaded = use_signal(|| false);

    let sync_epoch = crate::sync_refresh::use_sync_epoch();
    use_effect(move || {
        let _ = sync_epoch.read();
        spawn(async move {
            match bridge::invoke_list_action_records().await {
                Ok(list) => {
                    records.set(list);
                    error_msg.set(None);
                }
                Err(e) => error_msg.set(Some(e)),
            }
            loaded.set(true);
        });
    });

    let snapshot = records.read().clone();

    rsx! {
        div { class: "flex flex-col min-h-full",
            div { class: "sticky -top-4 md:-top-6 z-10 bg-obsidian-bg flex items-center gap-2 px-3 py-2 border-b border-obsidian-border/10",
                Button {
                    variant: ButtonVariant::Ghost,
                    size: ButtonSize::Sm,
                    onclick: move |_| on_back.call(()),
                    "Back"
                }
                span { class: "text-obsidian-text text-sm font-medium", "Permissions" }
            }

            if let Some(e) = error_msg.read().clone() {
                Banner { kind: BannerKind::Error, "{e}" }
            }

            div { class: "pt-3 text-obsidian-text-muted text-xs",
                "The assistant asks before doing anything. You can let it stop asking \
                 about things it has got right, and take that back at any time."
            }

            div { class: "flex-1 py-3 flex flex-col gap-3",
                if *loaded.read() && snapshot.is_empty() {
                    div { class: "text-obsidian-text-muted text-sm py-8 text-center",
                        "There is nothing it can do yet."
                    }
                }
                for record in snapshot.iter().cloned() {
                    PermissionRow {
                        key: "{record.action}",
                        record,
                        on_changed: move |_| {
                            spawn(async move {
                                if let Ok(list) = bridge::invoke_list_action_records().await {
                                    records.set(list);
                                }
                            });
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn PermissionRow(record: ActionRecord, on_changed: EventHandler<()>) -> Element {
    let busy = use_signal(|| false);
    let error_msg = use_signal(|| None::<String>);
    let action = use_signal(|| record.action.clone());

    fn toggle(
        mut busy: Signal<bool>,
        mut error_msg: Signal<Option<String>>,
        action: String,
        granted: bool,
        on_changed: EventHandler<()>,
    ) {
        busy.set(true);
        spawn(async move {
            match bridge::invoke_set_action_autonomy(&action, granted).await {
                Ok(()) => {
                    error_msg.set(None);
                    on_changed.call(());
                }
                Err(e) => error_msg.set(Some(e)),
            }
            busy.set(false);
        });
    }

    let granted = record.granted;
    let grantable = record.can_be_granted();

    rsx! {
        div { class: "rounded-md border border-obsidian-border/20 bg-obsidian-sidebar px-3 py-3 flex flex-col gap-2",
            div { class: "text-obsidian-text text-sm font-medium", "{crate::money::text(&record.action)}" }
            div { class: "text-obsidian-text-muted text-xs", "{record.evidence_label()}" }

            if !grantable {
                // The rule, stated where the control would otherwise be. An
                // absent toggle with no explanation reads as an oversight.
                div { class: "text-obsidian-text-muted text-xs italic",
                    "This one cannot be undone, so it will always ask."
                }
            } else if granted {
                div { class: "flex items-center gap-2 pt-1",
                    span { class: "text-obsidian-accent text-xs font-medium", "Does this without asking" }
                    Button {
                        variant: ButtonVariant::Ghost,
                        size: ButtonSize::Sm,
                        disabled: *busy.read(),
                        onclick: move |_| toggle(busy, error_msg, action.read().clone(), false, on_changed),
                        "Ask me again"
                    }
                }
            } else {
                div { class: "pt-1",
                    Button {
                        variant: ButtonVariant::Ghost,
                        size: ButtonSize::Sm,
                        disabled: *busy.read(),
                        onclick: move |_| toggle(busy, error_msg, action.read().clone(), true, on_changed),
                        "Stop asking me about this"
                    }
                }
            }

            if let Some(e) = error_msg.read().clone() {
                div { class: "text-obsidian-error text-xs", "{e}" }
            }
        }
    }
}

/// One conversation: the transcript, the pending state, and the follow-up box.
#[component]
fn ThreadDetail(
    thread_id: String,
    #[props(default)] draft: String,
    on_back: EventHandler<()>,
) -> Element {
    let mut view = use_signal(|| None::<AssistantThreadView>);
    let mut error_msg = use_signal(|| None::<String>);
    // Milliseconds the current question has been waiting, as this screen counts
    // it. Reset every time the pending question changes.
    let mut waited_ms = use_signal(|| 0i64);

    let mut proposals = use_signal(Vec::<AssistantProposal>::new);
    // `None` until the first read lands, `Some(false)` when the last one failed.
    // The outcome line speaks only after a good read: an empty list from a failed
    // fetch read as "No changes made", which is false (L-W20).
    let mut proposals_read = use_signal(|| None::<bool>);
    let mut reload = use_signal(|| 0u32);
    // A signal rather than a clone: the proposal cards are built inside an
    // `rsx!` loop, whose closures must be `Copy`, and a `String` captured there
    // moves on the first iteration.
    let card_thread_id = use_signal(|| thread_id.clone());

    let id_for_load = thread_id.clone();
    let sync_epoch = crate::sync_refresh::use_sync_epoch();
    use_effect(move || {
        let _ = sync_epoch.read();
        let _ = reload.read();
        let id = id_for_load.clone();
        spawn(async move {
            match bridge::invoke_read_assistant_thread(&id).await {
                Ok(v) => {
                    view.set(Some(v));
                    error_msg.set(None);
                }
                Err(e) => error_msg.set(Some(e)),
            }
            match bridge::invoke_read_thread_proposals(&id).await {
                Ok(list) => {
                    proposals.set(list);
                    proposals_read.set(Some(true));
                }
                Err(_) => proposals_read.set(Some(false)),
            }
        });
    });

    // While a question is outstanding, pull on a short interval. `trigger_sync`
    // pushes, pulls *and* projects, so one call covers getting the question out
    // and the answer back — there is no separate command to add.
    let id_for_poll = thread_id.clone();
    use_future(move || {
        let id = id_for_poll.clone();
        async move {
            loop {
                crate::timer::sleep_ms(POLL_MS).await;
                let pending = view.read().as_ref().and_then(|v| v.pending.clone());
                if pending.is_none() {
                    waited_ms.set(0);
                    continue;
                }
                waited_ms.with_mut(|w| *w += POLL_MS as i64);
                // A failed sync is not worth surfacing here: the next tick
                // retries, and the answer is durable on the server regardless.
                let _ = bridge::invoke_trigger_sync().await;
                if let Ok(v) = bridge::invoke_read_assistant_thread(&id).await {
                    let settled = v.pending.is_none();
                    if settled {
                        waited_ms.set(0);
                    }
                    view.set(Some(v));
                    // Only once the answer has landed: an answer and the
                    // proposals it made are appended in one batch, so before
                    // that there is nothing new to fetch.
                    if settled {
                        match bridge::invoke_read_thread_proposals(&id).await {
                            Ok(list) => {
                                proposals.set(list);
                                proposals_read.set(Some(true));
                            }
                            Err(_) => proposals_read.set(Some(false)),
                        }
                    }
                }
            }
        }
    });

    let snapshot = view.read().clone();
    let pending = snapshot.as_ref().and_then(|v| v.pending.clone());
    let messages = snapshot.map(|v| v.messages).unwrap_or_default();
    let offline_hint = pending.is_some() && *waited_ms.read() >= OFFLINE_HINT_MS;
    let id_for_send = thread_id.clone();

    rsx! {
        div { class: "flex flex-col min-h-full",
            div { class: "sticky -top-4 md:-top-6 z-10 bg-obsidian-bg flex items-center gap-2 px-3 py-2 border-b border-obsidian-border/10",
                Button {
                    variant: ButtonVariant::Ghost,
                    size: ButtonSize::Sm,
                    onclick: move |_| on_back.call(()),
                    "Back"
                }
            }

            if let Some(e) = error_msg.read().clone() {
                Banner { kind: BannerKind::Error, "{e}" }
            }

            div { class: "flex-1 py-3 flex flex-col gap-3",
                for message in messages.iter().cloned() {
                    MessageBubble { key: "{message.message_id}", message: message.clone() }

                    // The app's account of what the reply did, under the model's.
                    if !message.is_user() && message.failure_note().is_none() {
                        match *proposals_read.read() {
                            Some(true) => {
                                let mine: Vec<_> = proposals
                                    .read()
                                    .iter()
                                    .filter(|p| p.message_id == message.message_id)
                                    .cloned()
                                    .collect();
                                let outcome = crate::types::reply_outcome(&mine);
                                rsx! {
                                    div { class: "self-start pl-1 text-[11px] text-obsidian-text-muted",
                                        "{outcome}"
                                    }
                                }
                            }
                            Some(false) => rsx! {
                                div { class: "self-start pl-1 text-[11px] text-obsidian-text-muted flex items-center gap-2",
                                    "Couldn't load what this reply suggested."
                                    button {
                                        class: "underline",
                                        onclick: move |_| reload += 1,
                                        "Retry"
                                    }
                                }
                            },
                            None => rsx! {},
                        }
                    }

                    // Proposals sit under the answer that made them, so the
                    // reasoning and the decision are read together. The inbox
                    // screen is the same cards without that context, for
                    // proposals on conversations the user has moved past.
                    for proposal in proposals.read().iter()
                        .filter(|p| p.message_id == message.message_id)
                        .cloned()
                    {
                        ProposalCard {
                            key: "{proposal.proposal_id}",
                            proposal,
                            on_decided: move |_| {
                                let id = card_thread_id.read().clone();
                                spawn(async move {
                                    match bridge::invoke_read_thread_proposals(&id).await {
                                        Ok(list) => {
                                            proposals.set(list);
                                            proposals_read.set(Some(true));
                                        }
                                        Err(_) => proposals_read.set(Some(false)),
                                    }
                                });
                            },
                        }
                    }
                }

                if pending.is_some() {
                    div { class: "text-obsidian-text-muted text-sm italic",
                        if offline_hint {
                            div { class: "not-italic",
                                Banner {
                                    kind: BannerKind::Warn,
                                    "No answer yet. The assistant may not be running, or this device cannot reach your server. Your question is saved either way — it will be answered when the assistant comes back."
                                }
                            }
                        } else {
                            ThinkingLine { waited_ms: *waited_ms.read(), seed: thread_id.clone() }
                        }
                    }
                }
            }

            Composer {
                placeholder: "Ask a follow-up…".to_string(),
                initial: draft,
                on_send: move |text: String| {
                    let id = id_for_send.clone();
                    spawn(async move {
                        match bridge::invoke_ask_assistant(&text, Some(&id)).await {
                            // Re-read straight away so the question appears in the
                            // transcript without waiting for the first poll tick.
                            Ok(_) => {
                                waited_ms.set(0);
                                if let Ok(v) = bridge::invoke_read_assistant_thread(&id).await {
                                    view.set(Some(v));
                                }
                            }
                            Err(e) => error_msg.set(Some(e)),
                        }
                    });
                },
            }
        }
    }
}

#[component]
fn MessageBubble(message: AssistantMessage) -> Element {
    let is_user = message.is_user();
    let bubble = if is_user {
        "self-end max-w-[85%] bg-obsidian-accent/15 text-obsidian-text rounded-lg px-3 py-2 text-sm whitespace-pre-wrap"
    } else {
        "self-start max-w-[85%] bg-obsidian-sidebar text-obsidian-text rounded-lg px-3 py-2 text-sm whitespace-pre-wrap"
    };

    // An answer that never arrived says why, in prose. `stopped` codes are for
    // the log, not for a person deciding whether to ask again.
    let failure = message.failure_note();
    let citations = message.records_read.clone().unwrap_or_default();
    let titles = crate::citations::use_citation_titles(
        citations
            .iter()
            .map(|c| (c.kind.clone(), c.id.clone()))
            .collect(),
    );
    let read_people = crate::citations::use_person_names(
        citations
            .iter()
            .filter(|c| c.kind == "person")
            .map(|c| c.id.clone())
            .collect(),
    );
    let pieces = crate::citations::link_people(
        &crate::money::text(message.text.as_deref().unwrap_or_default()),
        if is_user { &[][..] } else { &read_people[..] },
    );

    rsx! {
        div { class: "flex flex-col gap-1",
            // Said before the text, not after. The reader needs to know this
            // was not their question *while* reading it — an answer to something
            // you never asked, rendered like one you did, reads as the assistant
            // volunteering opinions.
            if message.is_scheduled() {
                div { class: "self-end text-obsidian-text-muted text-xs",
                    "Asked on your behalf"
                }
            }
            div { class: "{bubble}",
                if let Some(note) = failure.clone() {
                    span { class: "text-obsidian-text-muted italic", "{note}" }
                } else {
                    for (i, piece) in pieces.into_iter().enumerate() {
                        {match piece {
                            crate::citations::Piece::Text(t) => rsx! { span { key: "{i}", "{t}" } },
                            crate::citations::Piece::Person { id, text } => rsx! {
                                span {
                                    key: "{i}",
                                    role: "link",
                                    tabindex: "0",
                                    class: "text-obsidian-accent underline decoration-obsidian-accent/40 underline-offset-2 cursor-pointer active:opacity-60",
                                    onclick: move |_| crate::citations::open_person(id.clone()),
                                    "{text}"
                                }
                            },
                        }}
                    }
                }
            }

            if !is_user && !citations.is_empty() {
                div { class: "self-start flex flex-wrap items-center gap-1 pl-1",
                    span { class: "text-obsidian-text-muted text-xs", "From:" }
                    for cite in citations.iter() {
                        crate::citations::CitationChip {
                            key: "{cite.kind}-{cite.id}",
                            kind: cite.kind.clone(),
                            id: cite.id.clone(),
                            label: crate::money::text(&crate::citations::chip_label(&titles, &cite.kind, &cite.id, cite.title.as_ref())),
                            named: titles.contains_key(&(cite.kind.clone(), cite.id.clone())),
                        }
                    }
                }
            }
        }
    }
}

/// The text box and its send button.
///
/// Enter sends and Shift+Enter breaks the line, which is the convention every
/// chat surface shares — but the button stays visible rather than relying on it,
/// because on a phone there is no Enter key doing that job.
/// Shown while an answer is being worked on, so the wait has something to watch.
/// A fixed list, picked by time: no model call. Ruling 20 (RULINGS.md).
const THINKING_LINES: &[&str] = &[
    "Leafing through your journal…",
    "Asking the ledger nicely…",
    "Untangling receipts…",
    "Cross-checking with past you…",
    "Dusting off old notes…",
    "Following the paper trail…",
    "Counting beans, carefully…",
    "Reading between the lines…",
    "Lining up the facts…",
    "Checking which accounts you actually use…",
    "Herding thoughts…",
    "Weighing the evidence…",
    "Making sure nothing is made up…",
    "Brewing a careful answer…",
];

/// How long each line stays up: two answer polls (`POLL_MS`), so it changes
/// evenly, the wait only advancing when a poll does.
const THINKING_LINE_MS: i64 = 2 * POLL_MS as i64;

/// The line to show after `waited_ms`, starting from a point that depends on the
/// thread so every conversation does not open the same way.
fn thinking_line(waited_ms: i64, seed: &str) -> &'static str {
    let start = seed
        .bytes()
        .fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
    let step = (waited_ms.max(0) / THINKING_LINE_MS) as usize;
    THINKING_LINES[(start + step) % THINKING_LINES.len()]
}

#[component]
fn ThinkingLine(waited_ms: i64, seed: String) -> Element {
    let line = thinking_line(waited_ms, &seed);
    rsx! {
        div { class: "not-italic flex items-center gap-2",
            span { class: "flex items-center gap-1", "aria-hidden": "true",
                span { class: "thinking-dot" }
                span { class: "thinking-dot", style: "animation-delay: 0.2s" }
                span { class: "thinking-dot", style: "animation-delay: 0.4s" }
            }
            span { key: "{line}", class: "animate-in fade-in duration-500", "{line}" }
        }
    }
}

#[component]
fn Composer(
    placeholder: String,
    /// Read once, at mount.
    #[props(default)]
    initial: String,
    on_send: EventHandler<String>,
) -> Element {
    let mut draft = use_signal(|| initial);

    let mut send = move || {
        let text = draft.read().trim().to_string();
        if text.is_empty() {
            return;
        }
        draft.set(String::new());
        on_send.call(text);
    };

    rsx! {
        // `items-stretch`: the button takes the text box's height. Aligned to the
        // bottom it sat beside a taller box and read as misplaced (S9, 2026-10-07).
        div { class: "sticky-composer bg-obsidian-bg flex items-stretch gap-2 pt-3 border-t border-obsidian-border/10",
            textarea {
                class: "flex-1 px-3 py-2 bg-obsidian-sidebar border border-obsidian-border/10 rounded-md text-obsidian-text text-sm outline-none focus:border-obsidian-accent resize-none",
                rows: 2,
                placeholder: "{placeholder}",
                value: "{draft}",
                oninput: move |e| draft.set(e.value()),
                onkeydown: move |e| {
                    if e.key() == Key::Enter && !e.modifiers().shift() {
                        e.prevent_default();
                        send();
                    }
                },
            }
            Button {
                variant: ButtonVariant::Primary,
                size: ButtonSize::Sm,
                onclick: move |_| send(),
                "Ask"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_waiting_line_moves_on_and_differs_by_thread() {
        let a0 = thinking_line(0, "thread-a");
        assert_ne!(a0, thinking_line(THINKING_LINE_MS, "thread-a"));
        assert_eq!(a0, thinking_line(THINKING_LINE_MS - 1, "thread-a"));
        let starts: std::collections::BTreeSet<_> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|t| thinking_line(0, t))
            .collect();
        assert!(starts.len() > 1, "every thread opened on the same line");
    }
    use crate::NavIntent;

    /// Every tab a reminder row can name needs a destination inside it. Not over `ALL_TABS`:
    /// the list is what `core::approvals::summary` can count, and Journal and Notes have no queue.
    #[test]
    fn every_tab_with_a_review_queue_names_where_to_land() {
        assert_eq!(
            intent_for(Tab::Finances),
            Some(NavIntent::FinancesReview),
            "the finances count merges batches and proposals; the card shows the split"
        );
        assert_eq!(
            intent_for(Tab::Archive),
            Some(NavIntent::ArchiveUnverified),
            "the archive count is documents with unchecked fields"
        );
    }

    /// A tab with nothing to review lands at its root, which is correct — the
    /// row is never drawn for one.
    #[test]
    fn a_tab_without_a_queue_has_no_destination() {
        assert_eq!(intent_for(Tab::Journal), None);
        assert_eq!(intent_for(Tab::Settings), None);
    }
}
