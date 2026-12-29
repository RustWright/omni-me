use chrono_tz::Tz;
use dioxus::prelude::*;

use crate::components::icon::{Icon, IconName};
use crate::components::primitives::{
    Banner, BannerKind, Button, ButtonSize, ButtonVariant, INPUT_CLASS, PageHeader, SegmentedNav,
};
use crate::continuity::use_continuity;
use crate::features::use_features;
use crate::money::MaskScope;
use crate::{
    AccentPref, ThemePref, bridge,
    types::{
        AutoImportSourceView, ConfigEntry, ConfigGroup, ConfigLayer, ConfigValue, Feature,
        SyncState, SyncStatus,
    },
    use_page_back,
};

/// The six groups the home screen lists, each opening its own page. Grouped by what the user is
/// doing, so a new domain adds a row to a group rather than another section at the bottom.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Group {
    Device,
    Look,
    Money,
    Planning,
    Assistant,
    Data,
}

impl Group {
    fn title(self, planning_on: bool) -> &'static str {
        match self {
            Group::Device => "Sync and this device",
            Group::Look => "Features and look",
            Group::Money => "Money",
            Group::Planning if planning_on => "Planning and alerts",
            Group::Planning => "Alerts",
            Group::Assistant => "Assistant",
            Group::Data => "Data",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Group::Device => IconName::Refresh,
            Group::Look => IconName::Eye,
            Group::Money => IconName::Wallet,
            Group::Planning => IconName::Calendar,
            Group::Assistant => IconName::Inbox,
            Group::Data => IconName::DocumentText,
        }
    }
}

#[component]
pub fn SettingsPage() -> Element {
    let features = use_features();
    let mut open = use_signal(|| None::<Group>);

    // Hardware back closes a group page before it leaves the tab.
    use_page_back(
        move || u32::from(open.read().is_some()),
        move || open.set(None),
    );

    let planning_on = features.on(Feature::Planning);
    let current = *open.read();
    rsx! {
        div { class: "max-w-3xl mx-auto w-full animate-in fade-in duration-300",
            match current {
                None => rsx! {
                    PageHeader { title: "Settings", class: "mb-6" }
                    SettingsHome { on_open: move |g| open.set(Some(g)) }
                },
                Some(group) => rsx! {
                    button {
                        class: "text-xs text-obsidian-text-muted hover:text-obsidian-text mb-2",
                        onclick: move |_| open.set(None),
                        "← Settings"
                    }
                    PageHeader { title: group.title(planning_on), class: "mb-6" }
                    GroupPage { group }
                },
            }
        }
    }
}

/// The text a config key currently resolves to, as a settings row shows it.
fn entry_display(entries: &[ConfigEntry], key: &str) -> Option<String> {
    entries
        .iter()
        .find(|e| e.key == key)
        .map(|e| e.effective.display())
}

/// An hour-of-day key as `HH:00`.
fn entry_hour(entries: &[ConfigEntry], key: &str) -> Option<String> {
    entries
        .iter()
        .find(|e| e.key == key)
        .and_then(|e| e.effective.as_int())
        .map(|h| format!("{h:02}:00"))
}

fn sync_state_label(state: &SyncState) -> &'static str {
    match state {
        // As the header's sync indicator reads it.
        SyncState::Idle => "Synced",
        SyncState::Syncing => "Syncing",
        SyncState::Retrying => "Sync retrying",
        SyncState::Error => "Sync failed",
    }
}

/// A source the user has to act on: it needs a reconnect, or it is not healthy.
fn source_needs_user(source: &AutoImportSourceView) -> bool {
    let reauth = source.auth_state.get("kind").and_then(|k| k.as_str()) == Some("needs_reauth");
    reauth || (!source.paused && source.health != "healthy")
}

#[component]
fn SettingsHome(on_open: EventHandler<Group>) -> Element {
    let features = use_features();
    let tz_signal: Signal<Tz> = use_context();
    let mut entries = use_signal(Vec::<ConfigEntry>::new);
    let mut sync_line = use_signal(String::new);
    let mut sources = use_signal(|| None::<Vec<AutoImportSourceView>>);
    let mut base_currency = use_signal(String::new);

    use_future(move || async move {
        if let Ok(list) = bridge::invoke_get_config().await {
            entries.set(list);
        }
    });
    use_future(move || async move {
        if let Ok(snapshot) = bridge::invoke_get_sync_status().await {
            sync_line.set(sync_state_label(&snapshot.status).to_string());
        }
    });
    // The boot feature set, read once: these sections configure subsystems started at launch.
    let auto_import_on = features.on(Feature::AutoImport);
    let finances_on = features.on(Feature::Finances);
    use_future(move || async move {
        if auto_import_on && let Ok(list) = bridge::invoke_list_auto_import_sources().await {
            sources.set(Some(list));
        }
        if finances_on && let Ok(code) = bridge::invoke_get_base_currency().await {
            base_currency.set(code);
        }
    });

    let entries_now = entries.read();
    let planning_on = features.on(Feature::Planning);

    let device_summary = {
        let sync = sync_line.read();
        let tz = tz_signal.read().name().to_string();
        if sync.is_empty() {
            tz
        } else {
            format!("{sync} · {tz}")
        }
    };

    let look_summary = {
        let toggles: Vec<&ConfigEntry> = entries_now
            .iter()
            .filter(|e| e.group == ConfigGroup::Features)
            .collect();
        let on = toggles
            .iter()
            .filter(|e| e.effective == ConfigValue::Bool(true))
            .count();
        let theme = entry_display(&entries_now, "appearance.theme").unwrap_or_default();
        match (toggles.is_empty(), theme.is_empty()) {
            (true, _) => String::new(),
            (false, true) => format!("{on} of {} features on", toggles.len()),
            (false, false) => format!("{on} of {} features on · {theme}", toggles.len()),
        }
    };

    let needs_user = sources
        .read()
        .as_ref()
        .map(|list| list.iter().filter(|s| source_needs_user(s)).count())
        .unwrap_or(0);
    let money_summary = {
        let mut parts = Vec::new();
        if !base_currency.read().is_empty() {
            parts.push(base_currency.read().clone());
        }
        if let Some(list) = sources.read().as_ref() {
            parts.push(format!("{} import sources", list.len()));
        }
        if parts.is_empty() {
            "Mail archive and import".to_string()
        } else {
            parts.join(" · ")
        }
    };

    let planning_summary = {
        let quiet = match (
            entry_hour(&entries_now, "notify.quiet_start"),
            entry_hour(&entries_now, "notify.quiet_end"),
        ) {
            (Some(s), Some(e)) => format!("quiet {s}–{e}"),
            _ => String::new(),
        };
        let bed = if planning_on {
            entry_display(&entries_now, "planning.bedtime").map(|b| format!("Bed {b}"))
        } else {
            None
        };
        match bed {
            Some(b) if !quiet.is_empty() => format!("{b} · {quiet}"),
            Some(b) => b,
            None => quiet,
        }
    };

    let assistant_summary = {
        let check_in = match entries_now
            .iter()
            .find(|e| e.key == "assistant.check_in")
            .map(|e| e.effective == ConfigValue::Bool(true))
        {
            Some(true) => {
                entry_hour(&entries_now, "assistant.check_in_hour").map(|h| format!("Check-in {h}"))
            }
            Some(false) => Some("No daily check-in".to_string()),
            None => None,
        };
        let turns = entry_display(&entries_now, "assistant.max_turns")
            .map(|t| format!("{t} turns per question"));
        [check_in, turns]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    };
    drop(entries_now);

    rsx! {
        div { class: "space-y-4",
            div { class: "rounded-xl border border-obsidian-border/10 bg-obsidian-sidebar/40",
                GroupRow {
                    group: Group::Device,
                    title: Group::Device.title(planning_on),
                    summary: device_summary,
                    chevron: false,
                    on_open,
                    Button {
                        variant: ButtonVariant::Secondary,
                        size: ButtonSize::Sm,
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            sync_line.set("Syncing".into());
                            spawn(async move {
                                match bridge::invoke_trigger_sync().await {
                                    Ok(SyncStatus { pulled, pushed }) => {
                                        sync_line.set(format!("Synced: {pulled} down, {pushed} up"));
                                    }
                                    Err(e) => sync_line.set(format!("Sync failed: {e}")),
                                }
                            });
                        },
                        "Sync now"
                    }
                }
            }
            div { class: "rounded-xl border border-obsidian-border/10 bg-obsidian-sidebar/40 divide-y divide-obsidian-border/5",
                GroupRow { group: Group::Look, title: Group::Look.title(planning_on), summary: look_summary, on_open }
                GroupRow {
                    group: Group::Money,
                    title: Group::Money.title(planning_on),
                    summary: money_summary,
                    badge: match needs_user {
                        0 => String::new(),
                        1 => "1 needs you".to_string(),
                        n => format!("{n} need you"),
                    },
                    on_open,
                }
                GroupRow { group: Group::Planning, title: Group::Planning.title(planning_on), summary: planning_summary, on_open }
                GroupRow { group: Group::Assistant, title: Group::Assistant.title(planning_on), summary: assistant_summary, on_open }
                GroupRow {
                    group: Group::Data,
                    title: Group::Data.title(planning_on),
                    summary: "Import and export, background jobs, wipe".to_string(),
                    on_open,
                }
            }
        }
    }
}

/// One home-screen row: icon, title, a one-line summary of the current state, and either an
/// action (`children`) or a chevron. The whole row opens the group.
#[component]
fn GroupRow(
    group: Group,
    title: &'static str,
    summary: String,
    #[props(default = String::new())] badge: String,
    /// False when the row carries its own action instead of a chevron.
    #[props(default = true)]
    chevron: bool,
    on_open: EventHandler<Group>,
    children: Element,
) -> Element {
    rsx! {
        div {
            class: "flex items-center gap-3 px-3 py-3 cursor-pointer active:bg-obsidian-border/5",
            role: "button",
            // Read by `tests/viewport-check.mjs`, which opens every group page.
            "data-settings-group": "{group:?}",
            onclick: move |_| on_open.call(group),
            div { class: "w-8 h-8 rounded-lg bg-obsidian-accent/15 text-obsidian-accent grid place-items-center shrink-0",
                Icon { name: group.icon(), class: "w-4 h-4" }
            }
            div { class: "flex-1 min-w-0",
                div { class: "text-sm font-semibold text-obsidian-text", "{title}" }
                if !summary.is_empty() {
                    div { class: "text-xs text-obsidian-text-muted truncate", "{summary}" }
                }
            }
            if !badge.is_empty() {
                span { class: "text-[11px] font-semibold text-amber-400 bg-amber-400/10 rounded-full px-2 py-0.5 whitespace-nowrap",
                    "{badge}"
                }
            }
            {children}
            if chevron {
                Icon { name: IconName::ChevronRight, class: "w-4 h-4 text-obsidian-text-muted shrink-0" }
            }
        }
    }
}

/// A group's page: the sections it holds. A section whose feature is off is not rendered at all
/// rather than disabled, since a control for something inert is worse than its absence.
#[component]
fn GroupPage(group: Group) -> Element {
    let features = use_features();
    match group {
        Group::Device => rsx! {
            SyncSection {}
            TimezoneSection {}
            UpdatesSection {}
            if features.on(Feature::Finances) {
                CacheSection {}
            }
        },
        // Features is never gated: it holds the switches.
        Group::Look => rsx! {
            ConfigSection { group: ConfigGroup::Features }
            ConfigSection { group: ConfigGroup::Appearance }
            if features.any(&[Feature::Journal, Feature::Notes]) {
                EditorSection {}
            }
            // Not gated on Finances: chat and documents carry amounts too.
            PrivacySection {}
        },
        Group::Money => rsx! {
            if features.on(Feature::AutoImport) {
                AutoImportSection {}
            }
            if features.on(Feature::Finances) {
                BaseCurrencySection {}
                AccountsSection {}
            }
            ConfigSection { group: ConfigGroup::Archive }
        },
        Group::Planning => rsx! {
            if features.on(Feature::Planning) {
                ConfigSection { group: ConfigGroup::Planning }
            }
            ConfigSection { group: ConfigGroup::Notifications }
        },
        Group::Assistant => rsx! {
            ConfigSection { group: ConfigGroup::Assistant }
            if features.on(Feature::Llm) {
                LlmProviderSection {}
            }
        },
        // Never gated: a wipe has to stay reachable with everything off, or a disabled
        // feature's data is both invisible and unremovable.
        Group::Data => rsx! {
            if features.any(&[Feature::Journal, Feature::Notes]) {
                super::import_export::ImportExportSection {}
            }
            super::jobs::JobsSection {}
            DangerZone {}
        },
    }
}

#[component]
fn SyncSection() -> Element {
    let mut server_url = use_signal(String::new);
    let mut device_id = use_signal(String::new);
    let mut sync_status = use_signal(|| None::<String>);
    let mut url_dirty = use_signal(|| false);
    // The token is write-only from the UI's side: `has_token` renders whether one is configured,
    // `token_input` holds what is being typed. The stored value is never fetched back, so it
    // cannot be shoulder-read off the screen or land in a screenshot.
    let mut has_token = use_signal(|| false);
    let mut token_input = use_signal(String::new);

    use_future(move || async move {
        if let Ok(info) = bridge::invoke_get_sync_info().await {
            server_url.set(info.server_url);
            device_id.set(info.device_id);
            has_token.set(info.has_server_token);
        }
    });

    rsx! {
            div { class: "mb-10 space-y-6",
                div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                    h2 { class: "text-lg font-bold text-obsidian-text", "Cloud Synchronization" }
                }

                // Device ID (read-only)
                div {
                    label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-2 block", "Local Device ID" }
                    div { class: "p-3 bg-obsidian-sidebar/60 border border-obsidian-border/5 rounded-lg font-mono text-xs text-obsidian-text-muted select-all",
                        "{device_id}"
                    }
                }

                // Server URL (editable)
                div {
                    label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-2 block", "Sync Server Address" }
                    div { class: "flex gap-2",
                        input {
                            class: "{INPUT_CLASS} flex-1 min-w-0",
                            r#type: "text",
                            value: "{server_url}",
                            oninput: move |e| {
                                server_url.set(e.value().clone());
                                url_dirty.set(true);
                            },
                        }
                        if *url_dirty.read() {
                            Button {
                                onclick: move |_| {
                                    let url = server_url.read().clone();
                                    spawn(async move {
                                        match bridge::invoke_update_server_url(&url).await {
                                            Ok(_) => {
                                                url_dirty.set(false);
                                                sync_status.set(Some("Server configuration updated.".into()));
                                            }
                                            Err(e) => sync_status.set(Some(format!("Error: {e}"))),
                                        }
                                    });
                                },
                                "Update"
                            }
                        }
                    }
                }

                // Server token (write-only)
                div {
                    label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-2 block",
                        "Server Token"
                    }
                    div { class: "flex gap-2",
                        input {
                            class: "{INPUT_CLASS} flex-1 min-w-0",
                            r#type: "password",
                            autocomplete: "off",
                            placeholder: if *has_token.read() { "Configured — type to replace" } else { "Not set" },
                            value: "{token_input}",
                            oninput: move |e| token_input.set(e.value().clone()),
                        }
                        Button {
                            onclick: move |_| {
                                let token = token_input.read().trim().to_string();
                                spawn(async move {
                                    match bridge::invoke_update_server_token(&token).await {
                                        Ok(_) => {
                                            token_input.set(String::new());
                                            has_token.set(!token.is_empty());
                                            sync_status.set(Some(
                                                "Server token saved. Restart the app so background sync picks it up.".into(),
                                            ));
                                        }
                                        Err(e) => sync_status.set(Some(format!("Error: {e}"))),
                                    }
                                });
                            },
                            "Save"
                        }
                    }
                    p { class: "text-[11px] text-obsidian-text-muted mt-2",
                        "Matches [server].auth_token in the box's credentials.toml. Leave blank if the box has no token configured."
                    }
                }

                div { class: "pt-4",
                    Button {
                        variant: ButtonVariant::Secondary,
                        full: true,
                        class: "shadow-lg active:scale-[0.99]",
                        onclick: move |_| {
                            sync_status.set(Some("Initiating sync...".into()));
                                        spawn(async move {
                                            match bridge::invoke_trigger_sync().await {
                                                Ok(synced_status) => {
                                                    let SyncStatus{pulled, pushed} = synced_status;
                                                    sync_status.set(Some(format!("Sync successful: {pulled} down, {pushed} up.")));
                                                }
                                                Err(e) => sync_status.set(Some(format!("Sync failed: {e}"))),
                                            }
                                        });
                        },
                        Icon { name: IconName::Refresh, class: "w-5 h-5" }
                        "Sync Now"
                    }
                }

                // Status display
                if let Some(status) = &*sync_status.read() {
                    Banner { kind: BannerKind::Info, class: "animate-in zoom-in-95 duration-200", "{status}" }
                }
            }

    }
}

#[component]
fn TimezoneSection() -> Element {
    let mut tz_signal: Signal<Tz> = use_context();
    let mut tz_input = use_signal(String::new);
    let mut tz_dirty = use_signal(|| false);
    let mut tz_status = use_signal(|| None::<String>);
    let mut tz_is_override = use_signal(|| false);

    use_future(move || async move {
        if let Ok(info) = bridge::invoke_get_timezone().await {
            tz_input.set(info.timezone);
            tz_is_override.set(info.is_override);
        }
    });

    rsx! {
            div { class: "mb-10 space-y-6",
                div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                    h2 { class: "text-lg font-bold text-obsidian-text", "Timezone" }
                }

                div {
                    label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-2 block",
                        if *tz_is_override.read() { "Timezone (Manual Override)" }
                        else { "Timezone (Auto-detected)" }
                    }
                    div { class: "flex gap-2",
                        input {
                            class: "{INPUT_CLASS} flex-1 min-w-0",
                            r#type: "text",
                            placeholder: "e.g. America/New_York",
                            value: "{tz_input}",
                            oninput: move |e| {
                                tz_input.set(e.value().clone());
                                tz_dirty.set(true);
                            },
                        }
                        if *tz_dirty.read() {
                            Button {
                                onclick: move |_| {
                                    let input = tz_input.read().clone();
                                    spawn(async move {
                                        match input.parse::<Tz>() {
                                            Ok(new_tz) => {
                                                match bridge::invoke_update_timezone(&input).await {
                                                    Ok(_) => {
                                                        tz_signal.set(new_tz);
                                                        tz_dirty.set(false);
                                                        tz_is_override.set(true);
                                                        tz_status.set(Some("Timezone updated.".into()));
                                                    }
                                                    Err(e) => tz_status.set(Some(format!("Error: {e}"))),
                                                }
                                            }
                                            Err(_) => tz_status.set(Some(format!("Invalid timezone: '{input}'. Use IANA format (e.g. America/New_York)."))),
                                        }
                                    });
                                },
                                "Update"
                            }
                        }
                    }
                }

                if *tz_is_override.read() {
                    button {
                        class: "text-sm text-obsidian-accent hover:underline",
                        onclick: move |_| {
                            spawn(async move {
                                match bridge::invoke_update_timezone("").await {
                                    Ok(_) => {
                                        if let Ok(info) = bridge::invoke_get_timezone().await {
                                            tz_input.set(info.timezone.clone());
                                            tz_is_override.set(info.is_override);
                                            if let Ok(tz) = info.timezone.parse::<Tz>() {
                                                tz_signal.set(tz);
                                            }
                                        }
                                        tz_dirty.set(false);
                                        tz_status.set(Some("Reset to auto-detected timezone.".into()));
                                    }
                                    Err(e) => tz_status.set(Some(format!("Error: {e}"))),
                                }
                            });
                        },
                        "Reset to auto-detected"
                    }
                }

                if let Some(status) = &*tz_status.read() {
                    Banner { kind: BannerKind::Info, class: "animate-in zoom-in-95 duration-200", "{status}" }
                }
            }

    }
}

/// Render a byte count as a short human-readable string. Uses binary units
/// (1024-step) because that's what filesystems actually report and the cap
/// in `commands::attachments` is expressed in MiB; mixing units here would
/// surface a confusing "you have 200 MB used, cap is 200 MB" off-by-decimal.
fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    }
}

/// ISO-4217 codes offered by the picker — the user's actual account currencies
/// first, then a few common ones. The backend accepts any 3-letter code, so this
/// list is just the convenient menu, not a hard constraint.
const CURRENCY_CODES: &[&str] = &["CAD", "USD", "EUR", "GBP", "AED", "AUD", "JPY", "CHF"];

// ── Configuration rows ──────────────────────────────────────────────────────

/// Heading and standing note for a config group.
fn group_meta(group: ConfigGroup) -> (&'static str, Option<&'static str>) {
    match group {
        ConfigGroup::Features => (
            "Features",
            Some(
                "Switching a feature off hides its tab and stops its background \
                 work; nothing is deleted, and turning it back on rebuilds from \
                 your history. Changes take effect at the next launch.",
            ),
        ),
        ConfigGroup::Appearance => ("Appearance", None),
        ConfigGroup::Archive => (
            "Archive & import",
            Some(
                "Mail from these senders is never archived or imported: a domain such \
                 as linkedin.com also covers its subdomains. Separate them with commas. \
                 Older mail, received before the date set here (2026-09-30, say), is \
                 archived a few messages at a time and never imported as transactions; \
                 anything its retention timer would already purge is left out. Empty \
                 means off. Applies from the next mail check.",
            ),
        ),
        ConfigGroup::Notifications => (
            "Notifications",
            Some(
                "Urgent alerts, such as a source that needs a code, are held during \
                 these hours and sent when they end. Once a day, at the summary hour, \
                 one silent notification lists what is waiting on review, and none \
                 is sent when nothing new has arrived. An alert kind set to Review \
                 waits for that summary instead of interrupting. A bank charge at or \
                 over the large-charge amount alerts once, in the charge's own \
                 currency. Hours are in the check-in time zone. Sent by the server \
                 through ntfy.",
            ),
        ),
        ConfigGroup::Planning => (
            "Planning",
            Some(
                "The day is planned from when you are actually up toward the bedtime \
                 target, less the evening routine. Name a routine to have its items' \
                 minutes taken off the start or end of the day. The morning plan is \
                 drafted at your first activity, or at the fallback hour if there is none \
                 by then. Hours are in the check-in time zone.",
            ),
        ),
        // Not "Assistant retrieval" any more: the turn budget governs the loop,
        // not how records are found, and a heading that named only retrieval
        // would make the one non-retrieval key here look misfiled.
        ConfigGroup::Assistant => (
            "Assistant",
            Some(
                "How the assistant finds records and how far it may go answering \
                 one question. These run wherever the assistant runs, not on this \
                 device, and apply the next time it starts. Changing the embedding \
                 model re-reads your whole history once.",
            ),
        ),
    }
}

/// The segments offered for a key's value, excluding the device layer's
/// "follow" option.
fn value_segments(entry: &ConfigEntry) -> Vec<(String, String)> {
    if let Some(choices) = &entry.choices {
        return choices
            .iter()
            .map(|c| (c.clone(), ConfigValue::Text(c.clone()).display()))
            .collect();
    }
    match entry.default {
        ConfigValue::Bool(_) => vec![
            ("true".to_string(), "On".to_string()),
            ("false".to_string(), "Off".to_string()),
        ],
        // No key of this kind has a control yet. Rendering nothing beats guessing
        // a widget — the row still reports the value, it just can't be changed
        // from here.
        _ => Vec::new(),
    }
}

fn value_to_segment(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Bool(b) => b.to_string(),
        ConfigValue::Int(n) => n.to_string(),
        ConfigValue::Text(t) => t.clone(),
    }
}

/// Map a segment back to a value. The empty key is the cleared / "follow"
/// segment, which is why this returns an `Option` rather than a value.
fn segment_to_value(entry: &ConfigEntry, segment: &str) -> Option<ConfigValue> {
    if segment.is_empty() {
        return None;
    }
    match entry.default {
        ConfigValue::Bool(_) => Some(ConfigValue::Bool(segment == "true")),
        ConfigValue::Int(_) => segment.parse().ok().map(ConfigValue::Int),
        ConfigValue::Text(_) => Some(ConfigValue::Text(segment.to_string())),
    }
}

/// One group of configuration keys.
///
/// Every write is followed by a full re-read rather than a local edit of the
/// row. The backend can legitimately decline a write — the config projection
/// orders by authoring time, so an event older than what is stored is dropped —
/// and a row that echoed the request would misreport exactly the thing this
/// screen exists to report.
#[component]
fn ConfigSection(group: ConfigGroup) -> Element {
    let mut entries = use_signal(Vec::<ConfigEntry>::new);
    let mut expanded = use_signal(|| None::<String>);
    let mut error = use_signal(|| None::<String>);
    let ThemePref(mut theme_pref) = use_context();
    let AccentPref(mut accent_pref) = use_context();

    use_future(move || async move {
        match bridge::invoke_get_config().await {
            Ok(list) => entries.set(list),
            Err(e) => error.set(Some(e)),
        }
    });

    let apply = move |(key, to_device, value): (String, bool, Option<ConfigValue>)| {
        spawn(async move {
            let written = if to_device {
                bridge::invoke_set_device_override(&key, value).await
            } else {
                bridge::invoke_set_global_config(&key, value).await
            };
            match written {
                Ok(()) => match bridge::invoke_get_config().await {
                    Ok(list) => {
                        // Push the theme through the shared signal rather than
                        // painting it here: the root owns `data-theme`, and one
                        // writer means the OS-preference listener and this
                        // control can't end up disagreeing about `system`.
                        let text_of = |key: &str| {
                            list.iter()
                                .find(|e| e.key == key)
                                .and_then(|e| match &e.effective {
                                    ConfigValue::Text(v) => Some(v.clone()),
                                    _ => None,
                                })
                        };
                        if let Some(theme) = text_of("appearance.theme") {
                            theme_pref.set(theme);
                        }
                        if let Some(accent) = text_of("appearance.accent") {
                            accent_pref.set(accent);
                        }
                        entries.set(list);
                        error.set(None);
                    }
                    Err(e) => error.set(Some(e)),
                },
                Err(e) => error.set(Some(e)),
            }
        });
    };

    let (heading, note) = group_meta(group);
    let rows: Vec<ConfigEntry> = entries
        .read()
        .iter()
        .filter(|e| e.group == group)
        .cloned()
        .collect();

    rsx! {
        div { class: "mb-10 space-y-4",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "{heading}" }
            }
            if let Some(note) = note {
                Banner { kind: BannerKind::Info, "{note}" }
            }
            div { class: "divide-y divide-obsidian-border/5",
                for entry in rows {
                    ConfigRow {
                        key: "{entry.key}",
                        entry: entry.clone(),
                        expanded: expanded.read().as_deref() == Some(entry.key.as_str()),
                        on_toggle: {
                            let row_key = entry.key.clone();
                            move |_| {
                                let open = expanded.read().as_deref() == Some(row_key.as_str());
                                expanded.set(if open { None } else { Some(row_key.clone()) });
                            }
                        },
                        on_change: apply,
                    }
                }
            }
            if let Some(e) = &*error.read() {
                Banner { kind: BannerKind::Error, "{e}" }
            }
        }
    }
}

/// A single key: the answer when collapsed, both layers when expanded.
#[component]
fn ConfigRow(
    entry: ConfigEntry,
    expanded: bool,
    on_toggle: EventHandler<()>,
    /// `(key, to_device, value)` — `to_device` picks the layer, `None` clears it.
    on_change: EventHandler<(String, bool, Option<ConfigValue>)>,
) -> Element {
    // Why the layer is named only when it is *not* the shared one: a row that
    // says "shared" on every line trains the eye to skip the suffix, and then the
    // one row that says "this device" reads the same as the rest.
    let origin = match entry.layer {
        ConfigLayer::Device => Some("this device"),
        ConfigLayer::Global | ConfigLayer::Default => None,
    };

    let segments = value_segments(&entry);
    let shared_active = entry
        .global
        .as_ref()
        .map(value_to_segment)
        .unwrap_or_else(|| value_to_segment(&entry.default));
    let device_active = entry
        .device
        .as_ref()
        .map(value_to_segment)
        .unwrap_or_default();

    let mut device_segments = vec![(String::new(), "Follow".to_string())];
    device_segments.extend(segments.iter().cloned());

    rsx! {
        div { class: "py-3",
            button {
                r#type: "button",
                // The viewport sweep opens every row by this; an expanded row is
                // where a long choice list overflows.
                "data-config-row": "{entry.key}",
                class: "w-full flex items-center justify-between gap-3 text-left",
                onclick: move |_| on_toggle.call(()),
                span { class: "text-sm font-medium text-obsidian-text min-w-0", "{entry.label}" }
                // A text value can be a whole prompt; unshrinkable, it once made
                // the page three screens wide. The expanded row shows it in full.
                span { class: "flex items-center gap-2 min-w-0 max-w-[50%]",
                    span { class: "text-sm text-obsidian-text-muted truncate",
                        "{entry.effective.display()}"
                        if let Some(origin) = origin {
                            span { class: "text-obsidian-accent", " · {origin}" }
                        }
                    }
                    Icon {
                        name: IconName::ChevronRight,
                        class: if expanded { "w-4 h-4 shrink-0 text-obsidian-text-muted rotate-90 transition-transform" } else { "w-4 h-4 shrink-0 text-obsidian-text-muted transition-transform" },
                    }
                }
            }
            if expanded && entry.choices.is_none() && matches!(entry.default, ConfigValue::Text(_)) {
                TextValueEditor { entry: entry.clone(), on_change }
            }

            if expanded && (!segments.is_empty() || entry.int_range.is_some()) {
                div { class: "mt-3 pl-1 space-y-3",
                    div {
                        label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-1.5 block",
                            "Shared"
                        }
                        if let Some(range) = entry.int_range {
                            Stepper {
                                // The shared row falls back to the built-in default
                                // when nothing is set, which is what it is serving.
                                value: entry.global.as_ref().and_then(ConfigValue::as_int)
                                    .or_else(|| entry.default.as_int())
                                    .unwrap_or(range.0),
                                range,
                                unset_label: None,
                                on_select: {
                                    let row_key = entry.key.clone();
                                    let row = entry.clone();
                                    move |seg: String| {
                                        on_change.call((row_key.clone(), false, segment_to_value(&row, &seg)))
                                    }
                                },
                            }
                        } else {
                            SegmentedNav {
                                items: segments.clone(),
                                active: shared_active,
                                on_select: {
                                    let row_key = entry.key.clone();
                                    let row = entry.clone();
                                    move |seg: String| {
                                        on_change.call((row_key.clone(), false, segment_to_value(&row, &seg)))
                                    }
                                },
                            }
                        }
                        if entry.global.is_none() {
                            p { class: "text-xs text-obsidian-text-muted mt-1.5",
                                "Not set — showing the built-in default."
                            }
                        }
                    }
                    div {
                        label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-1.5 block",
                            "This device"
                        }
                        if let Some(range) = entry.int_range {
                            div { class: "flex items-center gap-3 flex-wrap",
                                Stepper {
                                    value: entry.device.as_ref().and_then(ConfigValue::as_int)
                                        .unwrap_or_else(|| {
                                            entry.global.as_ref().and_then(ConfigValue::as_int)
                                                .or_else(|| entry.default.as_int())
                                                .unwrap_or(range.0)
                                        }),
                                    range,
                                    // A stepper cannot show "no value of its own" —
                                    // it always has a number under the cursor. Said in
                                    // words instead, or following the shared value
                                    // would look identical to overriding it with the
                                    // same number.
                                    unset_label: entry.device.is_none().then(|| "Follow".to_string()),
                                    on_select: {
                                        let row_key = entry.key.clone();
                                        let row = entry.clone();
                                        move |seg: String| {
                                            on_change.call((row_key.clone(), true, segment_to_value(&row, &seg)))
                                        }
                                    },
                                }
                                if entry.device.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "text-xs text-obsidian-accent underline",
                                        onclick: {
                                            let row_key = entry.key.clone();
                                            move |_| on_change.call((row_key.clone(), true, None))
                                        },
                                        "Follow shared"
                                    }
                                }
                            }
                        } else {
                            SegmentedNav {
                                items: device_segments,
                                active: device_active,
                                on_select: {
                                    let row_key = entry.key.clone();
                                    let row = entry.clone();
                                    move |seg: String| {
                                        on_change.call((row_key.clone(), true, segment_to_value(&row, &seg)))
                                    }
                                },
                            }
                        }
                        p { class: "text-xs text-obsidian-text-muted mt-1.5",
                            if entry.applies_immediately {
                                "Follow uses the shared value. Takes effect immediately."
                            } else {
                                "Follow uses the shared value. Takes effect at the next launch — what a feature registers is decided at startup."
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The editor for a free-text key with no fixed choices (bedtime, routine names, senders, the
/// check-in prompt): a shared value and an optional value for this device. Empty clears it.
/// The core validates the value, and a refusal shows in the section's banner.
#[component]
fn TextValueEditor(
    entry: ConfigEntry,
    on_change: EventHandler<(String, bool, Option<ConfigValue>)>,
) -> Element {
    let text_of = |v: &Option<ConfigValue>| v.as_ref().map(value_to_segment).unwrap_or_default();
    let default_text = value_to_segment(&entry.default);
    // Starts from the value in use, so a long one is edited rather than retyped.
    let shared_start = entry
        .global
        .as_ref()
        .map(value_to_segment)
        .unwrap_or(default_text.clone());
    let mut shared = use_signal(|| shared_start);
    let mut device = use_signal(|| text_of(&entry.device));
    // Long values (the check-in prompt) get a box that wraps.
    let long = value_to_segment(&entry.effective).len() > 60;
    let placeholder = if default_text.is_empty() {
        "Not set".to_string()
    } else {
        format!("Default: {default_text}")
    };
    let to_value = |text: &str| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| ConfigValue::Text(trimmed.to_string()))
    };
    let shared_key = entry.key.clone();
    let device_key = entry.key.clone();
    let label_class =
        "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-1.5 block";
    rsx! {
        div { class: "mt-3 pl-1 space-y-3",
            div {
                label { class: label_class, "Shared" }
                div { class: "flex gap-2 items-start",
                    if long {
                        textarea {
                            class: "{INPUT_CLASS} flex-1 min-w-0 min-h-24",
                            placeholder: "{placeholder}",
                            value: "{shared}",
                            oninput: move |e| shared.set(e.value()),
                        }
                    } else {
                        input {
                            class: "{INPUT_CLASS} flex-1 min-w-0",
                            r#type: "text",
                            placeholder: "{placeholder}",
                            value: "{shared}",
                            oninput: move |e| shared.set(e.value()),
                        }
                    }
                    Button {
                        size: ButtonSize::Sm,
                        onclick: move |_| {
                            on_change.call((shared_key.clone(), false, to_value(&shared.read())))
                        },
                        "Save"
                    }
                }
                p { class: "text-xs text-obsidian-text-muted mt-1.5",
                    "Saved empty, it goes back to the default. This device follows it unless set below."
                }
            }
            div {
                label { class: label_class, "This device" }
                div { class: "flex gap-2 items-start",
                    if long {
                        textarea {
                            class: "{INPUT_CLASS} flex-1 min-w-0 min-h-24",
                            placeholder: "Follows shared",
                            value: "{device}",
                            oninput: move |e| device.set(e.value()),
                        }
                    } else {
                        input {
                            class: "{INPUT_CLASS} flex-1 min-w-0",
                            r#type: "text",
                            placeholder: "Follows shared",
                            value: "{device}",
                            oninput: move |e| device.set(e.value()),
                        }
                    }
                    Button {
                        size: ButtonSize::Sm,
                        variant: ButtonVariant::Secondary,
                        onclick: move |_| {
                            on_change.call((device_key.clone(), true, to_value(&device.read())))
                        },
                        "Save"
                    }
                }
            }
        }
    }
}

/// A bounded number control for an `Int` config key.
///
/// Emits the segmented control's `String`, so a config value has one encoding. Bounds come from
/// the entry (`ConfigKey::int_range`), never restated, so it cannot offer a refused value.
#[component]
fn Stepper(
    value: i64,
    range: (i64, i64),
    /// Shown in place of a number when the layer has no value of its own.
    unset_label: Option<String>,
    on_select: EventHandler<String>,
) -> Element {
    let (lo, hi) = range;
    let showing_unset = unset_label.is_some();
    let step = move |delta: i64| {
        let next = (value + delta).clamp(lo, hi);
        on_select.call(next.to_string());
    };

    rsx! {
        div { class: "flex items-center gap-2",
            button {
                r#type: "button",
                class: "w-9 h-9 rounded-md border border-obsidian-border/20 text-obsidian-text disabled:opacity-30",
                disabled: !showing_unset && value <= lo,
                onclick: move |_| step(-1),
                "−"
            }
            span { class: "min-w-[5rem] text-center text-sm text-obsidian-text tabular-nums",
                if let Some(label) = unset_label.clone() {
                    "{label}"
                } else {
                    "{value}"
                }
            }
            button {
                r#type: "button",
                class: "w-9 h-9 rounded-md border border-obsidian-border/20 text-obsidian-text disabled:opacity-30",
                disabled: !showing_unset && value >= hi,
                onclick: move |_| step(1),
                "+"
            }
            span { class: "text-xs text-obsidian-text-muted ml-1", "{lo}–{hi}" }
        }
    }
}

/// Editor body text size. Sizes are px values, not vague labels, because the
/// setting maps to one CSS variable the editor theme reads — naming the number
/// keeps the control honest about what it does.
const EDITOR_FONT_SIZES: [(u32, &str); 4] = [
    (14, "Small"),
    (16, "Default"),
    (18, "Large"),
    (21, "Larger"),
];

#[component]
fn EditorSection() -> Element {
    let store = use_continuity();
    // `None` in the store means "stylesheet default", which is 16px — resolve it
    // here so the control always shows a concrete selection rather than nothing.
    let current_px = store.editor_font_px().unwrap_or(16);

    rsx! {
        div { class: "mb-10 space-y-6",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "Editor" }
            }
            div {
                label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-2 block",
                    "Body text size"
                }
                SegmentedNav {
                    items: EDITOR_FONT_SIZES
                        .iter()
                        .map(|(px, label)| (px.to_string(), (*label).to_string()))
                        .collect::<Vec<_>>(),
                    active: current_px.to_string(),
                    on_select: move |key: String| {
                        if let Ok(px) = key.parse::<u32>() {
                            // Store `None` for the default so a workspace that
                            // never touched this setting stays free of it.
                            store.set_editor_font_px(if px == 16 { None } else { Some(px) });
                        }
                    },
                }
                p { class: "text-xs text-obsidian-text-muted mt-2",
                    "Applies to the note and journal editors. Takes effect immediately."
                }
            }
        }
    }
}

/// How far the header's eye reaches.
#[component]
fn PrivacySection() -> Element {
    let store = use_continuity();
    let current = crate::money::scope();
    let note = match current {
        MaskScope::Amounts => {
            "Hides the amounts the app formats: balances, totals, transactions and amount fields."
        }
        MaskScope::Text => {
            "Also hides money written in text: chat replies, email bodies and subjects, descriptions and document fields."
        }
        MaskScope::Everything => "Also covers documents and photos until you tap Show on each one.",
    };
    rsx! {
        div { class: "mb-10 space-y-6",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "Privacy" }
            }
            div {
                label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-2 block",
                    "What the eye hides"
                }
                SegmentedNav {
                    items: MaskScope::ALL
                        .iter()
                        .map(|s| (s.key().to_string(), scope_label(*s).to_string()))
                        .collect::<Vec<_>>(),
                    active: current.key().to_string(),
                    on_select: move |key: String| {
                        if let Some(s) = MaskScope::ALL.into_iter().find(|s| s.key() == key) {
                            crate::money::set_scope(s);
                            store.persist_now();
                        }
                    },
                }
                p { class: "text-xs text-obsidian-text-muted mt-2", "{note}" }
                p { class: "text-xs text-obsidian-text-muted mt-1",
                    "The eye sits in the top bar. This device remembers it until you tap it again."
                }
            }
        }
    }
}

fn scope_label(s: MaskScope) -> &'static str {
    match s {
        MaskScope::Amounts => "Amounts",
        MaskScope::Text => "+ Text",
        MaskScope::Everything => "+ Documents",
    }
}

/// Base-currency picker (Phase 7.3). The selection persists server-side and is
/// read by the dashboard / accounts / budget aggregation as the FX base.
#[component]
fn BaseCurrencySection() -> Element {
    let mut current = use_signal(|| "CAD".to_string());
    let mut status = use_signal(|| None::<String>);

    use_future(move || async move {
        if let Ok(code) = bridge::invoke_get_base_currency().await {
            current.set(code);
        }
    });

    let selected = current.read().clone();

    rsx! {
        div { class: "mb-10 space-y-6",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "Base Currency" }
            }
            div {
                label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest mb-2 block",
                    "Currency for net worth, accounts, and budget totals"
                }
                select {
                    class: "{INPUT_CLASS}",
                    value: "{selected}",
                    onchange: move |e| {
                        let code = e.value();
                        spawn(async move {
                            match bridge::invoke_update_base_currency(&code).await {
                                Ok(_) => {
                                    status.set(Some(format!("Base currency set to {code}.")));
                                    current.set(code);
                                }
                                Err(e) => status.set(Some(format!("Error: {e}"))),
                            }
                        });
                    },
                    for code in CURRENCY_CODES {
                        option { value: "{code}", "{code}" }
                    }
                }
                p { class: "text-xs text-obsidian-text-muted mt-2",
                    "Foreign-currency holdings are converted to this currency on the dashboard and accounts screens using your latest recorded FX rates."
                }
            }
            if let Some(s) = &*status.read() {
                Banner { kind: BannerKind::Info, class: "animate-in zoom-in-95 duration-200", "{s}" }
            }
        }
    }
}

/// App self-update (app delivery / OTA). One wasm build ships to both targets,
/// so we ask `app_platform` on mount and drive the matching flow: Android pulls
/// the manifest → downloads + sha256-verifies the APK → hands it to the system
/// installer; desktop uses the Tauri updater plugin (download + signature-verify
/// + relaunch). Both derive their host from the configured sync server URL — the
/// box over the tailnet — so there's no separate endpoint to set up.
#[component]
fn UpdatesSection() -> Element {
    let mut platform = use_signal(|| None::<String>);
    let mut checking = use_signal(|| false);
    let mut working = use_signal(|| false);
    let mut check = use_signal(|| None::<bridge::UpdateCheckView>);
    let mut status = use_signal(|| None::<String>);

    use_future(move || async move {
        if let Ok(p) = bridge::invoke_app_platform().await {
            platform.set(Some(p));
        }
    });

    let is_android = platform.read().as_deref() == Some("android");
    let platform_label = match platform.read().as_deref() {
        Some("android") => "Android · over-the-air install",
        Some("desktop") => "Desktop · automatic self-update",
        _ => "Detecting platform…",
    };

    let run_check = move |_| {
        checking.set(true);
        status.set(None);
        check.set(None);
        spawn(async move {
            let res = if platform.read().as_deref() == Some("android") {
                bridge::invoke_check_for_app_update().await
            } else {
                bridge::invoke_check_desktop_update().await
            };
            match res {
                Ok(c) => check.set(Some(c)),
                Err(e) => status.set(Some(format!("Update check failed: {e}"))),
            }
            checking.set(false);
        });
    };

    let run_install = move |_| {
        let Some(c) = check.read().clone() else {
            return;
        };
        working.set(true);
        status.set(None);
        spawn(async move {
            if platform.read().as_deref() == Some("android") {
                status.set(Some("Downloading update…".into()));
                match bridge::invoke_download_android_update(&c.url, &c.sha256).await {
                    Ok(path) => {
                        status.set(Some("Verified. Opening installer…".into()));
                        match bridge::invoke_request_android_install(&path).await {
                            Ok(()) => status.set(Some(
                                "Follow the system prompt to finish installing.".into(),
                            )),
                            Err(e) => status.set(Some(format!("Couldn't start install: {e}"))),
                        }
                    }
                    Err(e) => status.set(Some(format!("Download failed: {e}"))),
                }
            } else {
                status.set(Some("Downloading & installing…".into()));
                match bridge::invoke_install_desktop_update().await {
                    // On success the app relaunches before this resolves; if it
                    // does return, the update completed without a restart.
                    Ok(()) => status.set(Some("Update installed — relaunching.".into())),
                    Err(e) => status.set(Some(format!("Install failed: {e}"))),
                }
            }
            working.set(false);
        });
    };

    rsx! {
        div { class: "mb-10 space-y-4",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "App Updates" }
            }

            p { class: "text-sm text-obsidian-text-muted",
                "Check for and install a newer build of the app. Updates are served by your "
                "sync server over your private network — no app store, no cable. "
                span { class: "text-obsidian-text", "{platform_label}" }
                "."
            }

            div { class: "flex items-center gap-3",
                Button {
                    variant: ButtonVariant::Secondary,
                    disabled: *checking.read() || *working.read() || platform.read().is_none(),
                    onclick: run_check,
                    if *checking.read() { "Checking…" } else { "Check for updates" }
                }
            }

            if let Some(c) = &*check.read() {
                if c.available {
                    div { class: "p-4 bg-obsidian-accent/5 border border-obsidian-accent/20 rounded-lg space-y-2 animate-in zoom-in-95 duration-200",
                        div { class: "flex items-center gap-2 text-sm text-obsidian-text",
                            span { class: "font-mono", "{c.current_version}" }
                            span { class: "text-obsidian-text-muted", "→" }
                            span { class: "font-mono font-bold text-obsidian-accent", "{c.latest_version}" }
                        }
                        if !c.notes.is_empty() {
                            p { class: "text-xs text-obsidian-text-muted whitespace-pre-line", "{c.notes}" }
                        }
                        Button {
                            disabled: *working.read(),
                            onclick: run_install,
                            if *working.read() {
                                "Working…"
                            } else if is_android {
                                "Download & install"
                            } else {
                                "Update & restart"
                            }
                        }
                    }
                } else {
                    Banner { kind: BannerKind::Success,
                        "You're on the latest version ("
                        span { class: "font-mono", "{c.current_version}" }
                        ")."
                    }
                }
            }

            if let Some(s) = &*status.read() {
                Banner { kind: BannerKind::Info, class: "animate-in zoom-in-95 duration-200", "{s}" }
            }
        }
    }
}

#[component]
fn CacheSection() -> Element {
    let mut size = use_signal(|| None::<u64>);
    let mut clearing = use_signal(|| false);
    let mut status = use_signal(|| None::<String>);

    let load_size = move || {
        spawn(async move {
            match bridge::invoke_attachment_cache_size().await {
                Ok(n) => size.set(Some(n)),
                Err(e) => status.set(Some(format!("Couldn't read cache size: {e}"))),
            }
        });
    };

    use_future(move || async move {
        if let Ok(n) = bridge::invoke_attachment_cache_size().await {
            size.set(Some(n));
        }
    });

    rsx! {
        div { class: "mb-10 space-y-4",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "Attachment Cache" }
            }

            p { class: "text-sm text-obsidian-text-muted",
                "Captured receipt photos and statement PDFs are mirrored on this device for "
                "offline viewing. The cache is capped at 200 MiB and auto-evicts the least-recently-used entries; "
                "you can also clear it manually here. Server copies are unaffected — anything cleared here is "
                "re-fetched on demand."
            }

            div { class: "flex items-center justify-between gap-4 p-4 bg-obsidian-sidebar/60 border border-obsidian-border/5 rounded-lg",
                div {
                    label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest block mb-1", "Used" }
                    div { class: "font-mono text-base text-obsidian-text",
                        match *size.read() {
                            Some(n) => format_bytes(n),
                            None => "…".to_string(),
                        }
                    }
                }
                Button {
                    variant: ButtonVariant::Secondary,
                    disabled: *clearing.read() || matches!(*size.read(), Some(0)),
                    onclick: move |_| {
                        clearing.set(true);
                        status.set(None);
                        spawn(async move {
                            match bridge::invoke_clear_attachment_cache().await {
                                Ok(freed) => {
                                    status.set(Some(format!("Cleared {} from cache.", format_bytes(freed))));
                                    size.set(Some(0));
                                }
                                Err(e) => status.set(Some(format!("Clear failed: {e}"))),
                            }
                            clearing.set(false);
                        });
                    },
                    if *clearing.read() { "Clearing…" } else { "Clear Cache" }
                }
            }

            button {
                class: "text-xs text-obsidian-text-muted hover:text-obsidian-accent hover:underline",
                onclick: move |_| load_size(),
                "Refresh size"
            }

            if let Some(s) = &*status.read() {
                Banner { kind: BannerKind::Info, class: "animate-in zoom-in-95 duration-200", "{s}" }
            }
        }
    }
}

/// The phrase the user must type to authorize a full data wipe.
/// Shown verbatim in the instructions so the user knows what to enter.
const WIPE_CONFIRM_PHRASE: &str = "wipe everything zkqp";

/// Decides whether the final "Confirm Wipe" button should be enabled.
///
/// Called on every keystroke with the current `armed` flag and typed input.
/// Returning `true` arms the destructive click; `false` keeps it disabled.
fn is_wipe_confirmed(armed: bool, typed: &str) -> bool {
    armed && typed == WIPE_CONFIRM_PHRASE
}

#[component]
fn DangerZone() -> Element {
    let mut armed = use_signal(|| false);
    let mut confirm_input = use_signal(String::new);
    let mut wiping = use_signal(|| false);
    let mut wipe_status = use_signal(|| None::<String>);

    let can_commit = is_wipe_confirmed(*armed.read(), &confirm_input.read());

    rsx! {
        div { class: "mb-10 space-y-4",
            div { class: "border-b border-error/40 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-error", "Danger Zone" }
            }

            p { class: "text-sm text-obsidian-text-muted",
                "Deletes every event and projection row on this device. "
                "Other devices are unaffected — they keep their data. "
                "If this device has previously synced, running Sync Now afterward "
                "will repopulate data from the server; turn off the server URL "
                "first if you want a permanent local-only reset. Cannot be undone."
            }

            if !*armed.read() {
                Button {
                    variant: ButtonVariant::Danger,
                    onclick: move |_| {
                        armed.set(true);
                        wipe_status.set(None);
                    },
                    "Wipe all data…"
                }
            } else {
                div { class: "space-y-3 p-4 bg-error/10 border border-error/40 rounded-lg animate-in fade-in duration-200",
                    p { class: "text-sm text-error",
                        "Type "
                        span { class: "font-mono px-1.5 py-0.5 bg-error/20 rounded", "{WIPE_CONFIRM_PHRASE}" }
                        " to confirm."
                    }
                    input {
                        class: "w-full px-3 py-2 bg-obsidian-bg border border-error/40 rounded-lg text-obsidian-text outline-none focus:border-error transition-colors font-mono text-sm",
                        r#type: "text",
                        value: "{confirm_input}",
                        autocomplete: "off",
                        autocorrect: "off",
                        autocapitalize: "off",
                        spellcheck: "false",
                        "data-1p-ignore": "true",
                        onpaste: move |e| { e.prevent_default(); },
                        oncut: move |e| { e.prevent_default(); },
                        ondrop: move |e| { e.prevent_default(); },
                        oninput: move |e| confirm_input.set(e.value()),
                    }
                    div { class: "flex gap-2",
                        button {
                            class: "px-4 py-2 bg-error text-obsidian-bg font-bold rounded-lg hover:bg-error/90 transition-colors disabled:opacity-40 disabled:hover:bg-error disabled:cursor-not-allowed",
                            disabled: !can_commit || *wiping.read(),
                            onclick: move |_| {
                                wiping.set(true);
                                wipe_status.set(None);
                                spawn(async move {
                                    match bridge::invoke_wipe_all_data(WIPE_CONFIRM_PHRASE).await {
                                        Ok(_) => {
                                            wipe_status.set(Some("All local data wiped.".into()));
                                            armed.set(false);
                                            confirm_input.set(String::new());
                                        }
                                        Err(e) => wipe_status.set(Some(format!("Wipe failed: {e}"))),
                                    }
                                    wiping.set(false);
                                });
                            },
                            if *wiping.read() { "Wiping…" } else { "Confirm Wipe" }
                        }
                        Button {
                            variant: ButtonVariant::Secondary,
                            onclick: move |_| {
                                armed.set(false);
                                confirm_input.set(String::new());
                                wipe_status.set(None);
                            },
                            "Cancel"
                        }
                    }
                }
            }

            if let Some(status) = &*wipe_status.read() {
                Banner { kind: BannerKind::Error, "{status}" }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Auto-Import Sources (Phase 3.9)
// ---------------------------------------------------------------------------

/// Render the "X ago" label for a `last_tick_at` ISO timestamp. Returns
/// "never" when the source hasn't ticked yet. Coarse buckets — auto-import
/// runs at 30-min cadence so second-level precision is noise.
pub(super) fn format_relative_time(iso: Option<&str>) -> String {
    let Some(iso) = iso else {
        return "never".into();
    };
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return iso.to_string();
    };
    let secs = chrono::Utc::now()
        .signed_duration_since(at.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// Map the wire-format `health` string to a (label, badge-classes) pair.
/// `wire_health` is one of
/// `"healthy" | "stale" | "degraded" | "dropping" | "unknown"`.
pub(super) fn health_badge(wire_health: &str) -> (&'static str, &'static str) {
    match wire_health {
        "healthy" => ("Healthy", "bg-success/15 text-success border-success/30"),
        // A job's run is waiting on a code or a reconnect.
        "needs_user" => ("Needs you", "bg-error/15 text-error border-error/30"),
        "stale" => ("Stale", "bg-warn/15 text-warn border-warn/30"),
        "degraded" => ("Degraded", "bg-error/15 text-error border-error/30"),
        // The tick *worked* and still lost rows. Shown in the error colour
        // rather than the warning one on purpose: a failing source is loud and
        // retries, whereas a dropping one looks fine while money goes missing.
        "dropping" => ("Dropping rows", "bg-error/15 text-error border-error/30"),
        _ => (
            "Unknown",
            "bg-obsidian-border/5 text-obsidian-text-muted border-obsidian-border/10",
        ),
    }
}

/// Render the one-line subtitle: outcome digest + relative tick time.
///
/// A successful tick now reports its disposition, not just an append count.
/// The previous version read `events_appended` and printed "no new events" on
/// zero — which is the same line a source shows while discarding every row it
/// fetched. Rows the user must act on are called out explicitly, and an absent
/// disposition reads as unknown rather than as a clean tick.
fn outcome_summary(outcome: &serde_json::Value) -> String {
    match outcome.get("kind").and_then(|k| k.as_str()) {
        Some("success") => {
            let Some(sum) = outcome.get("summary") else {
                return "Last tick: succeeded (no detail reported)".into();
            };
            let num = |k: &str| sum.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            let (fetched, appended) = (num("fetched"), num("appended"));
            let lost = num("unmapped") + num("failed");
            if lost > 0 {
                // Deliberately alarming: this is the state that used to render
                // as a routine "no new events".
                return format!(
                    "Last tick: DROPPED {lost} of {fetched} row(s) — not in the ledger"
                );
            }
            if appended == 0 {
                if fetched == 0 {
                    "Last tick: no new data".into()
                } else {
                    format!("Last tick: {fetched} row(s), all already recorded")
                }
            } else {
                format!("Last tick: {appended} of {fetched} row(s) appended")
            }
        }
        Some("failure") => {
            let err = outcome
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("(no error)");
            format!("Last tick failed: {err}")
        }
        _ => "Not yet run".into(),
    }
}

/// Source name from a config-definition JSON object.
fn config_name(def: &serde_json::Value) -> Option<String> {
    def.get("name").and_then(|v| v.as_str()).map(str::to_string)
}

/// One-line human summary of a config definition for the management list.
fn config_summary(def: &serde_json::Value) -> String {
    match def.get("type").and_then(|v| v.as_str()).unwrap_or("?") {
        "csv" => {
            let path = def.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let account = def.get("account").and_then(|v| v.as_str()).unwrap_or("");
            format!("CSV · {path} → {account}")
        }
        "subprocess" => {
            let cmd = def.get("command").and_then(|v| v.as_str()).unwrap_or("");
            format!("Subprocess · {cmd}")
        }
        "rest" => {
            let url = def.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let account = def.get("account").and_then(|v| v.as_str()).unwrap_or("");
            format!("REST · {url} → {account}")
        }
        other => other.to_string(),
    }
}

#[component]
fn AutoImportSection() -> Element {
    let mut sources: Signal<Option<Vec<AutoImportSourceView>>> = use_signal(|| None);
    let mut configs: Signal<Option<Vec<serde_json::Value>>> = use_signal(|| None);
    let mut loading_msg = use_signal(|| None::<String>);
    let ticking = use_signal(|| None::<String>);
    // Name of the source whose pause/resume request is in flight (#367), so its
    // row can show "Pausing…"/"Resuming…" and disable the toggle meanwhile.
    let pausing = use_signal(|| None::<String>);
    let mut show_form = use_signal(|| false);
    let mut edit_target = use_signal(|| None::<serde_json::Value>);

    // Re-pull both the *configured* definitions and the *running* status.
    let refresh = move || {
        spawn(async move {
            match bridge::invoke_list_auto_import_sources().await {
                Ok(list) => sources.set(Some(list)),
                Err(e) => loading_msg.set(Some(format!("Couldn't load running sources: {e}"))),
            }
            match bridge::invoke_list_source_configs().await {
                Ok(list) => configs.set(Some(list)),
                Err(e) => loading_msg.set(Some(format!("Couldn't load source configs: {e}"))),
            }
        });
    };

    use_future(move || async move {
        if let Ok(list) = bridge::invoke_list_auto_import_sources().await {
            sources.set(Some(list));
        }
        if let Ok(list) = bridge::invoke_list_source_configs().await {
            configs.set(Some(list));
        }
    });

    // By-name lookup of running status so a configured row can show its live
    // health — an added source spawns into the registry immediately, so it
    // appears here on the next refresh (live add/remove).
    let runtime_list = sources.read().clone().unwrap_or_default();
    let running: std::collections::HashMap<String, AutoImportSourceView> = runtime_list
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();

    rsx! {
        div { class: "mb-10 space-y-4",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4 flex items-center justify-between",
                h2 { class: "text-lg font-bold text-obsidian-text", "Auto-Import Sources" }
                button {
                    class: "text-xs text-obsidian-text-muted hover:text-obsidian-accent hover:underline",
                    onclick: move |_| refresh(),
                    "Refresh"
                }
            }

            p { class: "text-sm text-obsidian-text-muted",
                "Background pullers that import transactions from configured sources — "
                "CSV files and subprocess helpers (plus, in private builds, bank adapters). "
                "Add or remove generic sources below; changes save on the server and apply "
                "live — no restart."
            }

            // --- Configured sources (editable) ---
            div { class: "space-y-2",
                div { class: "flex items-center justify-between",
                    h3 { class: "text-sm font-semibold text-obsidian-text", "Configured sources" }
                    button {
                        class: "text-xs px-2 py-1 rounded bg-obsidian-accent/10 text-obsidian-accent hover:bg-obsidian-accent/20 transition-colors",
                        onclick: move |_| { edit_target.set(None); show_form.set(true); },
                        "+ Add source"
                    }
                }

                if *show_form.read() {
                    AddSourceForm {
                        initial: edit_target.read().clone(),
                        on_saved: move |_: ()| {
                            show_form.set(false);
                            edit_target.set(None);
                            loading_msg.set(Some("Saved — applied live.".into()));
                            refresh();
                        },
                        on_cancel: move |_: ()| { show_form.set(false); edit_target.set(None); },
                    }
                }

                match configs.read().as_ref() {
                    None => rsx! {
                        div { class: "text-sm text-obsidian-text-muted italic", "Loading…" }
                    },
                    Some(list) if list.is_empty() => rsx! {
                        div { class: "p-3 bg-obsidian-sidebar/40 border border-obsidian-border/5 rounded-lg text-sm text-obsidian-text-muted",
                            "No generic sources configured yet. Use “+ Add source” to declare a CSV file or a subprocess helper."
                        }
                    },
                    Some(list) => {
                        let defs = list.clone();
                        rsx! {
                            div { class: "space-y-2",
                                for def in defs.into_iter() {
                                    {
                                        let nm = config_name(&def);
                                        let run = nm.as_ref().and_then(|n| running.get(n)).cloned();
                                        rsx! {
                                            ConfiguredSourceRow {
                                                def: def.clone(),
                                                running_health: run.map(|s| s.health),
                                                on_edit: move |d: serde_json::Value| {
                                                    edit_target.set(Some(d));
                                                    show_form.set(true);
                                                },
                                                on_removed: move |_: ()| {
                                                    loading_msg.set(Some("Removed — applied live.".into()));
                                                    refresh();
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // --- Running now (live status) ---
            div { class: "space-y-2 pt-2",
                h3 { class: "text-sm font-semibold text-obsidian-text", "Running now" }
                match &*sources.read() {
                    None => rsx! {
                        div { class: "text-sm text-obsidian-text-muted italic", "Loading…" }
                    },
                    Some(list) if list.is_empty() => rsx! {
                        div { class: "p-3 bg-obsidian-sidebar/40 border border-obsidian-border/5 rounded-lg text-sm text-obsidian-text-muted",
                            "Nothing running yet. Added sources start ticking immediately; built-in bank sources (private builds) appear here once they tick."
                        }
                    },
                    Some(list) => {
                        let rows = list.clone();
                        rsx! {
                            div { class: "space-y-2",
                                for src in rows.into_iter() {
                                    AutoImportRow {
                                        source: src.clone(),
                                        ticking_now: ticking.read().as_deref() == Some(src.name.as_str()),
                                        pausing_now: pausing.read().as_deref() == Some(src.name.as_str()),
                                        on_toggle_paused: {
                                            let name = src.name.clone();
                                            let mut pausing = pausing;
                                            let mut sources = sources;
                                            let mut loading_msg = loading_msg;
                                            move |want_paused: bool| {
                                                let name = name.clone();
                                                pausing.set(Some(name.clone()));
                                                spawn(async move {
                                                    let result =
                                                        bridge::invoke_set_source_paused(&name, want_paused).await;
                                                    match result {
                                                        Ok(()) => loading_msg.set(Some(format!(
                                                            "'{name}' {}.",
                                                            if want_paused { "paused" } else { "resumed" }
                                                        ))),
                                                        Err(e) => loading_msg.set(Some(format!(
                                                            "Couldn't {} '{name}': {e}",
                                                            if want_paused { "pause" } else { "resume" }
                                                        ))),
                                                    }
                                                    pausing.set(None);
                                                    // Re-pull so the row reflects the new paused state.
                                                    if let Ok(list) = bridge::invoke_list_auto_import_sources().await {
                                                        sources.set(Some(list));
                                                    }
                                                });
                                            }
                                        },
                                        on_tick: {
                                            let name = src.name.clone();
                                            let mut ticking = ticking;
                                            let mut sources = sources;
                                            let mut loading_msg = loading_msg;
                                            move |_: ()| {
                                                let name = name.clone();
                                                ticking.set(Some(name.clone()));
                                                spawn(async move {
                                                    let result = bridge::invoke_trigger_auto_import_tick(&name).await;
                                                    match result {
                                                        Ok(r) if r.lost() > 0 => loading_msg.set(Some(format!(
                                                            "Manual tick on '{name}' DROPPED {} of {} row(s) — check the account map.",
                                                            r.lost(),
                                                            r.fetched
                                                        ))),
                                                        Ok(r) => loading_msg.set(Some(format!(
                                                            "Manual tick on '{name}' appended {} of {} row(s).",
                                                            r.appended, r.fetched
                                                        ))),
                                                        Err(e) => loading_msg.set(Some(format!(
                                                            "Manual tick on '{name}' failed: {e}"
                                                        ))),
                                                    }
                                                    ticking.set(None);
                                                    // Re-pull status after the tick so the
                                                    // row reflects the new last_outcome.
                                                    if let Ok(list) = bridge::invoke_list_auto_import_sources().await {
                                                        sources.set(Some(list));
                                                    }
                                                });
                                            }
                                        },
                                        on_reauth_success: {
                                            let mut sources = sources;
                                            move |_: ()| {
                                                // A successful reconnect clears the source's
                                                // NeedsReauth server-side; re-pull so the row
                                                // drops back to its normal health state.
                                                spawn(async move {
                                                    if let Ok(list) = bridge::invoke_list_auto_import_sources().await {
                                                        sources.set(Some(list));
                                                    }
                                                });
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(msg) = &*loading_msg.read() {
                Banner { kind: BannerKind::Info, class: "animate-in zoom-in-95 duration-200", "{msg}" }
            }
        }
    }
}

/// Accounts section (3.9 auto-detected). The balance-bearing accounts
/// (Assets / Liabilities / Unmatched) are derived automatically from the ledger
/// — there's no list to maintain. This section is overrides-only: rename an
/// account for a friendlier label, or hide one from the Accounts screen + net
/// worth. Applies live (it emits an `account_added` override event).
#[component]
fn AccountsSection() -> Element {
    let mut accounts = use_signal(Vec::<bridge::DetectedAccountView>::new);
    let mut loaded = use_signal(|| false);

    use_future(move || async move {
        if let Ok(list) = bridge::invoke_list_detected_accounts().await {
            accounts.set(list);
        }
        loaded.set(true);
    });

    rsx! {
        div { class: "mb-10 space-y-4",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "Accounts" }
            }
            p { class: "text-sm text-obsidian-text-muted",
                "Your asset & liability accounts are detected automatically from your ledger — "
                "nothing to add or maintain. Rename one for a friendlier label, hide an account "
                "you don't want counted on the Accounts screen or in net worth, or mark the "
                "accounts you'd actually spend from as "
                span { class: "text-obsidian-text", "Liquid" }
                " so \"Can I afford…\" answers against spendable money."
            }

            if !*loaded.read() {
                p { class: "text-xs text-obsidian-text-muted", "Loading…" }
            } else if accounts.read().is_empty() {
                p { class: "text-xs text-obsidian-text-muted",
                    "No accounts yet — they appear here once transactions reference them."
                }
            } else {
                div { class: "space-y-1.5",
                    for acct in accounts.read().iter().cloned() {
                        AccountOverrideRow {
                            key: "{acct.account}",
                            account: acct.account.clone(),
                            display_name: acct.display_name.clone(),
                            hidden: acct.hidden,
                            is_liquid: acct.is_liquid,
                            on_changed: move |_| {
                                spawn(async move {
                                    if let Ok(list) = bridge::invoke_list_detected_accounts().await {
                                        accounts.set(list);
                                    }
                                });
                            },
                        }
                    }
                }
            }
        }
    }
}

/// One detected account row: a rename field + a Liquid toggle + a Hide/Unhide
/// toggle. Saves via `set_account_override` and asks the parent to reload so the
/// list reflects the new state. Each save resends all three knobs (rename /
/// hidden / liquid) so flipping one preserves the others. Hidden rows render
/// dimmed; liquid rows carry a small "Liquid" badge.
#[component]
fn AccountOverrideRow(
    account: String,
    display_name: Option<String>,
    hidden: bool,
    is_liquid: bool,
    on_changed: EventHandler<()>,
) -> Element {
    let mut name_input = use_signal(|| display_name.clone().unwrap_or_default());
    let mut saving = use_signal(|| false);
    let row_dim = if hidden { "opacity-50" } else { "" };

    // `w-full`, not `flex-1`: the input's parent is a block, so flex sizing never
    // applied and the default input width ran 42px under the Liquid button.
    let inp = "w-full min-w-0 px-2 py-1 bg-obsidian-bg border border-obsidian-border/10 rounded text-sm text-obsidian-text placeholder:text-obsidian-text-muted focus:border-obsidian-accent/60 focus:outline-none disabled:opacity-50";

    // Current rename value → Option (empty = clear the override label).
    let current_name = move || {
        let v = name_input.read().trim().to_string();
        if v.is_empty() { None } else { Some(v) }
    };

    // Liquid toggle styling: active (emerald) when marked, muted otherwise.
    let liquid_btn = if is_liquid {
        "shrink-0 px-2.5 py-1 bg-success/15 border border-success/40 text-success text-xs font-semibold rounded hover:bg-success/25 transition-colors disabled:opacity-40"
    } else {
        "shrink-0 px-2.5 py-1 bg-obsidian-border/5 border border-obsidian-border/10 text-obsidian-text-muted text-xs font-semibold rounded hover:bg-obsidian-border/10 transition-colors disabled:opacity-40"
    };

    rsx! {
        div { class: "flex items-center gap-2 p-2 rounded border border-obsidian-border/5 bg-obsidian-sidebar/40 {row_dim}",
            div { class: "flex-1 min-w-0",
                input {
                    class: inp,
                    placeholder: "{account}",
                    value: "{name_input}",
                    disabled: *saving.read(),
                    oninput: move |e| name_input.set(e.value()),
                    onchange: {
                        let account = account.clone();
                        move |_| {
                            let account = account.clone();
                            let dn = current_name();
                            saving.set(true);
                            spawn(async move {
                                let _ = bridge::invoke_set_account_override(account, dn, hidden, is_liquid).await;
                                saving.set(false);
                                on_changed.call(());
                            });
                        }
                    },
                }
                // `min-w-0` on BOTH the flex row and the truncating span. A flex
                // item defaults to `min-width: auto`, which refuses to shrink
                // below its content's intrinsic width — and `truncate` does not
                // change that, it only clips once the box is already narrow. So
                // a long real account name pushed this row wider than its parent
                // and shoved the badge under the buttons instead of ellipsising.
                div { class: "flex items-center gap-1.5 mt-0.5 min-w-0",
                    span { class: "font-mono text-[10px] text-obsidian-text-muted/70 truncate min-w-0", "{account}" }
                    if is_liquid {
                        span { class: "shrink-0 px-1.5 py-0.5 rounded text-[9px] font-semibold uppercase tracking-wide bg-success/15 text-success",
                            "Liquid"
                        }
                    }
                }
            }
            button {
                class: "{liquid_btn}",
                disabled: *saving.read(),
                title: "Count this account as spendable money in \"Can I afford…\"",
                onclick: {
                    let account = account.clone();
                    move |_| {
                        let account = account.clone();
                        let dn = current_name();
                        saving.set(true);
                        spawn(async move {
                            let _ = bridge::invoke_set_account_override(account, dn, hidden, !is_liquid).await;
                            saving.set(false);
                            on_changed.call(());
                        });
                    }
                },
                if is_liquid { "Liquid" } else { "Mark Liquid" }
            }
            button {
                class: "shrink-0 px-2.5 py-1 bg-obsidian-border/5 border border-obsidian-border/10 text-obsidian-text text-xs font-semibold rounded hover:bg-obsidian-border/10 transition-colors disabled:opacity-40",
                disabled: *saving.read(),
                onclick: {
                    let account = account.clone();
                    move |_| {
                        let account = account.clone();
                        let dn = current_name();
                        saving.set(true);
                        spawn(async move {
                            let _ = bridge::invoke_set_account_override(account, dn, !hidden, is_liquid).await;
                            saving.set(false);
                            on_changed.call(());
                        });
                    }
                },
                if hidden { "Unhide" } else { "Hide" }
            }
        }
    }
}

/// Read-only report of the server's LLM endpoint.
///
/// Not editable on purpose: the endpoint is per-role deployment config, set in
/// `credentials.toml` on the host. It answers "is a model wired, and which one".
#[component]
fn LlmProviderSection() -> Element {
    let mut cfg = use_signal(|| None::<bridge::LlmConfigView>);
    let mut loaded = use_signal(|| false);

    use_future(move || async move {
        if let Ok(v) = bridge::invoke_get_llm_config().await {
            cfg.set(Some(v));
        }
        loaded.set(true);
    });

    let row = "flex justify-between gap-4 py-1.5 text-sm";
    let key = "text-obsidian-text-muted shrink-0";
    let val = "text-obsidian-text text-right break-all font-mono text-xs";

    rsx! {
        div { class: "mb-10 space-y-4",
            div { class: "border-b border-obsidian-border/5 pb-2 mb-4",
                h2 { class: "text-lg font-bold text-obsidian-text", "LLM Endpoint" }
            }

            match &*cfg.read() {
                Some(c) if c.model.is_some() => rsx! {
                    p { class: "text-sm text-obsidian-text-muted",
                        "The model that processes your notes — tagging, task and expense "
                        "extraction. Configured on the server."
                    }
                    div { class: "rounded border border-obsidian-border/10 px-3 py-2",
                        div { class: row,
                            span { class: key, "Model" }
                            span { class: val, "{c.model.clone().unwrap_or_default()}" }
                        }
                        div { class: row,
                            span { class: key, "Endpoint" }
                            span { class: val, "{c.base_url.clone().unwrap_or_default()}" }
                        }
                        div { class: row,
                            span { class: key, "API key" }
                            span { class: val,
                                if c.has_key { "configured" } else { "none (fine for local servers)" }
                            }
                        }
                        div { class: row,
                            span { class: key, "Reads documents" }
                            span { class: val, if c.vision { "yes" } else { "no" } }
                        }
                    }
                },
                Some(_) => rsx! {
                    Banner { kind: BannerKind::Info,
                        "No model is configured, so notes are not processed. Set the [llm] "
                        "section in credentials.toml on the server."
                    }
                },
                None if *loaded.read() => rsx! {
                    Banner { kind: BannerKind::Info, "Could not reach the server for LLM status." }
                },
                None => rsx! {
                    p { class: "text-sm text-obsidian-text-muted", "Loading…" }
                },
            }
        }
    }
}

#[component]
fn AutoImportRow(
    source: AutoImportSourceView,
    ticking_now: bool,
    pausing_now: bool,
    on_tick: EventHandler<()>,
    /// Toggle the runtime off-switch (#367). The bool is the *desired* paused
    /// state — `true` to pause, `false` to resume — which the parent relays to
    /// the server and then refreshes the row.
    on_toggle_paused: EventHandler<bool>,
    on_reauth_success: EventHandler<()>,
) -> Element {
    let (label, badge_classes) = health_badge(&source.health);
    let paused = source.paused;
    let relative = format_relative_time(source.last_tick_at.as_deref());
    let summary = outcome_summary(&source.last_outcome);

    // Re-auth is orthogonal to health: `health` answers "is data flowing" (a
    // transient blip you wait out), while `auth_state` answers "must the user
    // act". A `needs_reauth` source surfaces an inline Reconnect affordance so
    // the one-time code can be entered in-app — never via SSH to the host.
    let needs_reauth =
        source.auth_state.get("kind").and_then(|k| k.as_str()) == Some("needs_reauth");
    let reauth_reason = source
        .auth_state
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or("This source's session has expired — reconnect to resume importing.")
        .to_string();
    let can_reauth = needs_reauth && source.reauth_capable;
    let name = source.name.clone();

    let mut show_otp = use_signal(|| false);
    let mut otp = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    // (is_error, text) — green confirmation vs red rejection/error.
    let mut msg = use_signal(|| None::<(bool, String)>);

    rsx! {
        div { class: "p-4 bg-obsidian-sidebar/60 border border-obsidian-border/5 rounded-lg",
            div { class: "flex items-start justify-between gap-4 mb-2",
                div { class: "min-w-0 flex-1",
                    div { class: "flex items-center gap-2 mb-1 min-w-0",
                        span { class: "font-mono text-sm text-obsidian-text truncate min-w-0", "{source.name}" }
                        span {
                            class: "shrink-0 text-[10px] font-bold uppercase tracking-widest px-2 py-0.5 rounded border {badge_classes}",
                            "{label}"
                        }
                        if paused {
                            span {
                                class: "text-[10px] font-bold uppercase tracking-widest px-2 py-0.5 rounded border border-obsidian-border/15 bg-obsidian-border/5 text-obsidian-text-muted",
                                "Paused"
                            }
                        }
                    }
                    div { class: "text-xs text-obsidian-text-muted",
                        if paused { "Paused — not auto-importing until resumed." } else { "{summary}" }
                    }
                    div { class: "text-[10px] text-obsidian-text-muted/70 mt-1 font-mono",
                        "Last tick: {relative} · interval: {source.interval_secs / 60}m"
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    // Runtime off-switch (#367): live-abort / resume the source's
                    // scheduler task. Available on every running row — including
                    // compiled bank sources that have no config to edit.
                    Button {
                        variant: if paused { ButtonVariant::Primary } else { ButtonVariant::Ghost },
                        size: ButtonSize::Sm,
                        disabled: pausing_now,
                        onclick: move |_| on_toggle_paused.call(!paused),
                        if pausing_now {
                            if paused { "Resuming…" } else { "Pausing…" }
                        } else if paused {
                            "Resume"
                        } else {
                            "Pause"
                        }
                    }
                    // Manual fetch is meaningless while paused (and for a paused
                    // runaway source, a fetch is exactly what we don't want) — so
                    // it's disabled until the source is resumed.
                    Button {
                        variant: ButtonVariant::Secondary,
                        size: ButtonSize::Sm,
                        disabled: ticking_now || paused,
                        onclick: move |_| on_tick.call(()),
                        if ticking_now { "Fetching…" } else { "Fetch now" }
                    }
                }
            }

            if needs_reauth {
                div { class: "mt-2 p-3 rounded-lg bg-warn/10 border border-warn/30 space-y-2",
                    div { class: "flex items-start justify-between gap-3",
                        div { class: "min-w-0",
                            div { class: "text-[10px] font-bold uppercase tracking-widest text-warn mb-0.5",
                                "Reconnect needed"
                            }
                            div { class: "text-xs text-obsidian-text-muted", "{reauth_reason}" }
                        }
                        if can_reauth && !*show_otp.read() {
                            button {
                                class: "shrink-0 px-3 py-1.5 bg-warn/20 border border-warn/40 text-warn text-xs font-semibold rounded hover:bg-warn/30 transition-colors",
                                onclick: move |_| {
                                    show_otp.set(true);
                                    msg.set(None);
                                },
                                "Reconnect"
                            }
                        }
                    }

                    if can_reauth && *show_otp.read() {
                        div { class: "space-y-2",
                            label { class: "text-[10px] font-bold text-obsidian-text-muted uppercase tracking-widest block",
                                "Authenticator code"
                            }
                            div { class: "flex items-center gap-2",
                                input {
                                    class: "w-32 px-3 py-1.5 bg-obsidian-sidebar border border-obsidian-border/15 rounded text-obsidian-text text-sm font-mono tracking-[0.4em] text-center outline-none focus:border-obsidian-accent transition-colors disabled:opacity-40",
                                    r#type: "text",
                                    inputmode: "numeric",
                                    autocomplete: "one-time-code",
                                    maxlength: "6",
                                    placeholder: "······",
                                    value: "{otp}",
                                    disabled: *submitting.read(),
                                    oninput: move |e| {
                                        // Keep digits only, cap at 6 — TOTP is a 6-digit code.
                                        let cleaned: String =
                                            e.value().chars().filter(|c| c.is_ascii_digit()).take(6).collect();
                                        otp.set(cleaned);
                                    },
                                }
                                Button {
                                    size: ButtonSize::Sm,
                                    disabled: *submitting.read() || otp.read().len() != 6,
                                    onclick: {
                                        let name = name.clone();
                                        move |_| {
                                            let name = name.clone();
                                            let code = otp.read().clone();
                                            submitting.set(true);
                                            msg.set(None);
                                            spawn(async move {
                                                let result = bridge::invoke_reauth_source(&name, &code).await;
                                                submitting.set(false);
                                                match result {
                                                    Ok(outcome) => match outcome
                                                        .get("status")
                                                        .and_then(|s| s.as_str())
                                                    {
                                                        Some("active") => {
                                                            msg.set(Some((
                                                                false,
                                                                "Reconnected — session refreshed.".into(),
                                                            )));
                                                            otp.set(String::new());
                                                            show_otp.set(false);
                                                            on_reauth_success.call(());
                                                        }
                                                        Some("invalid_otp") => {
                                                            msg.set(Some((
                                                                true,
                                                                "Sign-in refused — check the code and try again.".into(),
                                                            )));
                                                            otp.set(String::new());
                                                        }
                                                        Some("not_supported") => {
                                                            msg.set(Some((
                                                                true,
                                                                "This source can't be reconnected from here.".into(),
                                                            )));
                                                        }
                                                        _ => {
                                                            let m = outcome
                                                                .get("message")
                                                                .and_then(|m| m.as_str())
                                                                .unwrap_or("Reconnect failed — please try again.")
                                                                .to_string();
                                                            msg.set(Some((true, m)));
                                                        }
                                                    },
                                                    Err(e) => {
                                                        msg.set(Some((true, format!("Reconnect failed: {e}"))))
                                                    }
                                                }
                                            });
                                        }
                                    },
                                    if *submitting.read() { "Reconnecting…" } else { "Submit" }
                                }
                                Button {
                                    variant: ButtonVariant::Ghost,
                                    size: ButtonSize::Sm,
                                    disabled: *submitting.read(),
                                    onclick: move |_| {
                                        show_otp.set(false);
                                        otp.set(String::new());
                                        msg.set(None);
                                    },
                                    "Cancel"
                                }
                            }
                            if *submitting.read() {
                                div { class: "text-[11px] text-obsidian-text-muted",
                                    "If your provider asks you to approve this sign-in on your phone, approve it now."
                                }
                            }
                        }
                    }

                    if needs_reauth && !source.reauth_capable {
                        div { class: "text-[10px] text-obsidian-text-muted/70",
                            "This source can't be reconnected from the app — check its credentials on the server."
                        }
                    }

                    if let Some((is_err, text)) = &*msg.read() {
                        div {
                            class: if *is_err { "text-[11px] text-error" } else { "text-[11px] text-success" },
                            "{text}"
                        }
                    }
                }
            }
        }
    }
}

/// One row in the *Configured sources* list (3.7). Shows the definition's name,
/// type summary, and its live status — a running source borrows the live health
/// badge; one that isn't currently running (e.g. disabled) shows a neutral
/// "not running". Offers Edit (re-open the form prefilled) + Remove.
#[component]
fn ConfiguredSourceRow(
    def: serde_json::Value,
    running_health: Option<String>,
    on_edit: EventHandler<serde_json::Value>,
    on_removed: EventHandler<()>,
) -> Element {
    let name = config_name(&def).unwrap_or_else(|| "(unnamed)".into());
    let summary = config_summary(&def);
    let enabled = def.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    let mut removing = use_signal(|| false);
    let mut err = use_signal(|| None::<String>);

    let (badge_label, badge_classes): (String, &'static str) = match &running_health {
        Some(h) => {
            let (label, classes) = health_badge(h);
            (label.to_string(), classes)
        }
        None => (
            "not running".into(),
            "bg-obsidian-border/5 text-obsidian-text-muted border border-obsidian-border/10",
        ),
    };

    rsx! {
        div { class: "p-3 bg-obsidian-sidebar/60 border border-obsidian-border/10 rounded-lg",
            div { class: "flex items-center justify-between gap-2",
                div { class: "min-w-0",
                    div { class: "flex items-center gap-2 min-w-0",
                        span { class: "font-mono text-sm text-obsidian-text truncate min-w-0", "{name}" }
                        span { class: "shrink-0 text-[10px] px-1.5 py-0.5 rounded {badge_classes}", "{badge_label}" }
                        if !enabled {
                            span { class: "shrink-0 text-[10px] px-1.5 py-0.5 rounded bg-obsidian-border/5 text-obsidian-text-muted",
                                "disabled"
                            }
                        }
                    }
                    div { class: "text-xs text-obsidian-text-muted truncate mt-0.5", "{summary}" }
                }
                div { class: "flex items-center gap-1 shrink-0",
                    button {
                        class: "text-xs px-2 py-1 rounded hover:bg-obsidian-border/5 text-obsidian-text-muted hover:text-obsidian-text transition-colors",
                        onclick: {
                            let def = def.clone();
                            move |_| on_edit.call(def.clone())
                        },
                        "Edit"
                    }
                    button {
                        class: "text-xs px-2 py-1 rounded hover:bg-error/10 text-obsidian-text-muted hover:text-error transition-colors disabled:opacity-50",
                        disabled: *removing.read(),
                        onclick: {
                            let name = name.clone();
                            move |_| {
                                let name = name.clone();
                                removing.set(true);
                                err.set(None);
                                spawn(async move {
                                    match bridge::invoke_remove_source_config(&name).await {
                                        Ok(()) => on_removed.call(()),
                                        Err(e) => {
                                            err.set(Some(e));
                                            removing.set(false);
                                        }
                                    }
                                });
                            }
                        },
                        if *removing.read() { "Removing…" } else { "Remove" }
                    }
                }
            }
            if let Some(e) = &*err.read() {
                div { class: "text-xs text-error mt-1", "{e}" }
            }
        }
    }
}

/// Add / edit a config-driven source (3.7). Builds the source definition as an
/// untyped JSON object (the client crate has no `core::auto_import` types) and
/// posts it; the server validates + persists. `initial = Some(def)` is edit
/// mode (the name is the key, so it's locked); `None` is add mode.
#[component]
fn AddSourceForm(
    initial: Option<serde_json::Value>,
    on_saved: EventHandler<()>,
    on_cancel: EventHandler<()>,
) -> Element {
    let is_edit = initial.is_some();
    let init = initial.clone().unwrap_or_else(|| serde_json::json!({}));
    let g = |k: &str| {
        init.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let gcol = |k: &str| {
        init.get("columns")
            .and_then(|c| c.get(k))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let gfield = |k: &str| {
        init.get("fields")
            .and_then(|c| c.get(k))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let or = |s: String, dflt: &str| if s.is_empty() { dflt.to_string() } else { s };

    let mut name = use_signal(|| g("name"));
    let mut kind = use_signal(|| or(g("type"), "csv"));
    // csv fields
    let mut path = use_signal(|| g("path"));
    let mut account = use_signal(|| g("account"));
    let mut commodity = use_signal(|| or(g("commodity"), "CAD"));
    let mut has_header = use_signal(|| {
        init.get("has_header")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    });
    let mut date_format = use_signal(|| or(g("date_format"), "%Y-%m-%d"));
    let mut col_date = use_signal(|| or(gcol("date"), "Date"));
    let mut col_amount = use_signal(|| or(gcol("amount"), "Amount"));
    let mut col_desc = use_signal(|| or(gcol("description"), "Description"));
    let mut col_id = use_signal(|| gcol("id"));
    // subprocess fields
    let mut command = use_signal(|| g("command"));
    let mut args = use_signal(|| {
        init.get("args")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    });
    // rest fields (account / commodity / date_format reuse the csv signals above)
    let mut rest_url = use_signal(|| g("url"));
    let mut rest_records_path = use_signal(|| g("records_path"));
    let mut rest_date = use_signal(|| or(gfield("date"), "date"));
    let mut rest_amount = use_signal(|| or(gfield("amount"), "amount"));
    let mut rest_desc = use_signal(|| or(gfield("description"), "description"));
    let mut rest_id = use_signal(|| gfield("id"));
    let mut auth_header = use_signal(|| g("auth_header"));
    let mut auth_prefix = use_signal(|| or(g("auth_prefix"), "Bearer "));
    let mut secret_ref = use_signal(|| g("secret_ref"));

    let mut saving = use_signal(|| false);
    let mut err = use_signal(|| None::<String>);

    let lbl = "block text-xs text-obsidian-text-muted mb-1";
    let inp = INPUT_CLASS;

    let submit = move |_| {
        let nm = name.read().trim().to_string();
        if nm.is_empty() {
            err.set(Some("Name is required.".into()));
            return;
        }
        if !nm
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            err.set(Some(
                "Name may contain only letters, numbers, dashes, and underscores.".into(),
            ));
            return;
        }

        let source = if kind.read().as_str() == "csv" {
            let path_v = path.read().trim().to_string();
            let account_v = account.read().trim().to_string();
            if path_v.is_empty() {
                err.set(Some("File path is required.".into()));
                return;
            }
            if account_v.is_empty() {
                err.set(Some("Account is required.".into()));
                return;
            }
            let mut cols = serde_json::json!({
                "date": col_date.read().trim(),
                "amount": col_amount.read().trim(),
                "description": col_desc.read().trim(),
            });
            let id_v = col_id.read().trim().to_string();
            if !id_v.is_empty() {
                cols["id"] = serde_json::json!(id_v);
            }
            serde_json::json!({
                "name": nm,
                "type": "csv",
                "enabled": true,
                "path": path_v,
                "account": account_v,
                "commodity": or(commodity.read().trim().to_string(), "CAD"),
                "has_header": *has_header.read(),
                "date_format": or(date_format.read().trim().to_string(), "%Y-%m-%d"),
                "columns": cols,
            })
        } else if kind.read().as_str() == "rest" {
            let url_v = rest_url.read().trim().to_string();
            let account_v = account.read().trim().to_string();
            if url_v.is_empty() {
                err.set(Some("URL is required.".into()));
                return;
            }
            if account_v.is_empty() {
                err.set(Some("Account is required.".into()));
                return;
            }
            let mut fields = serde_json::json!({
                "date": rest_date.read().trim(),
                "amount": rest_amount.read().trim(),
                "description": rest_desc.read().trim(),
            });
            let id_v = rest_id.read().trim().to_string();
            if !id_v.is_empty() {
                fields["id"] = serde_json::json!(id_v);
            }
            let mut src = serde_json::json!({
                "name": nm,
                "type": "rest",
                "enabled": true,
                "url": url_v,
                "account": account_v,
                "commodity": or(commodity.read().trim().to_string(), "CAD"),
                "date_format": or(date_format.read().trim().to_string(), "%Y-%m-%d"),
                "records_path": rest_records_path.read().trim(),
                "fields": fields,
            });
            // Auth is optional: only attach when both a header and a secret name
            // are given (mirrors RestSource::with_auth's blank-skips guard).
            let header_v = auth_header.read().trim().to_string();
            let secret_v = secret_ref.read().trim().to_string();
            if !header_v.is_empty() && !secret_v.is_empty() {
                src["auth_header"] = serde_json::json!(header_v);
                src["auth_prefix"] = serde_json::json!(auth_prefix.read().trim());
                src["secret_ref"] = serde_json::json!(secret_v);
            }
            src
        } else {
            let command_v = command.read().trim().to_string();
            if command_v.is_empty() {
                err.set(Some("Command is required.".into()));
                return;
            }
            let arg_vec: Vec<String> = args.read().split_whitespace().map(str::to_string).collect();
            serde_json::json!({
                "name": nm,
                "type": "subprocess",
                "enabled": true,
                "command": command_v,
                "args": arg_vec,
            })
        };

        saving.set(true);
        err.set(None);
        spawn(async move {
            match bridge::invoke_add_source_config(source).await {
                Ok(()) => on_saved.call(()),
                Err(e) => {
                    err.set(Some(e));
                    saving.set(false);
                }
            }
        });
    };

    rsx! {
        div { class: "p-4 bg-obsidian-sidebar/60 border border-obsidian-accent/30 rounded-lg space-y-3",
            div { class: "text-sm font-semibold text-obsidian-text",
                if is_edit { "Edit source" } else { "Add source" }
            }

            div { class: "grid grid-cols-2 gap-3",
                div {
                    label { class: lbl, "Name" }
                    input {
                        class: inp,
                        r#type: "text",
                        placeholder: "my-checking",
                        value: "{name}",
                        disabled: is_edit,
                        oninput: move |e| name.set(e.value()),
                    }
                }
                div {
                    label { class: lbl, "Type" }
                    select {
                        class: inp,
                        value: "{kind}",
                        onchange: move |e| kind.set(e.value()),
                        option { value: "csv", "CSV file" }
                        option { value: "rest", "REST API" }
                        option { value: "subprocess", "Subprocess helper" }
                    }
                }
            }

            if kind.read().as_str() == "csv" {
                div { class: "space-y-3",
                    div {
                        label { class: lbl, "File path (on server)" }
                        input { class: inp, placeholder: "/data/imports/checking.csv", value: "{path}", oninput: move |e| path.set(e.value()) }
                    }
                    div { class: "grid grid-cols-2 gap-3",
                        div {
                            label { class: lbl, "Account" }
                            input { class: inp, placeholder: "Assets:Bank:Chequing", value: "{account}", oninput: move |e| account.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Commodity" }
                            input { class: inp, placeholder: "CAD", value: "{commodity}", oninput: move |e| commodity.set(e.value()) }
                        }
                    }
                    div { class: "grid grid-cols-3 gap-3",
                        div {
                            label { class: lbl, "Date column" }
                            input { class: inp, value: "{col_date}", oninput: move |e| col_date.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Amount column" }
                            input { class: inp, value: "{col_amount}", oninput: move |e| col_amount.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Description column" }
                            input { class: inp, value: "{col_desc}", oninput: move |e| col_desc.set(e.value()) }
                        }
                    }
                    div { class: "grid grid-cols-2 gap-3",
                        div {
                            label { class: lbl, "Id column (optional)" }
                            input { class: inp, placeholder: "Ref", value: "{col_id}", oninput: move |e| col_id.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Date format" }
                            input { class: inp, placeholder: "%Y-%m-%d", value: "{date_format}", oninput: move |e| date_format.set(e.value()) }
                        }
                    }
                    label { class: "flex items-center gap-2 text-xs text-obsidian-text-muted",
                        input {
                            r#type: "checkbox",
                            checked: *has_header.read(),
                            onchange: move |e| has_header.set(e.value() == "true"),
                        }
                        "File has a header row"
                    }
                }
            } else if kind.read().as_str() == "rest" {
                div { class: "space-y-3",
                    div {
                        label { class: lbl, "Endpoint URL" }
                        input { class: inp, placeholder: "https://api.bank.com/v1/transactions", value: "{rest_url}", oninput: move |e| rest_url.set(e.value()) }
                    }
                    div { class: "grid grid-cols-2 gap-3",
                        div {
                            label { class: lbl, "Account" }
                            input { class: inp, placeholder: "Assets:Bank:Chequing", value: "{account}", oninput: move |e| account.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Commodity" }
                            input { class: inp, placeholder: "CAD", value: "{commodity}", oninput: move |e| commodity.set(e.value()) }
                        }
                    }
                    div {
                        label { class: lbl, "Records path (dotted; blank = the response is the array)" }
                        input { class: inp, placeholder: "data.transactions", value: "{rest_records_path}", oninput: move |e| rest_records_path.set(e.value()) }
                    }
                    div { class: "grid grid-cols-3 gap-3",
                        div {
                            label { class: lbl, "Date path" }
                            input { class: inp, value: "{rest_date}", oninput: move |e| rest_date.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Amount path" }
                            input { class: inp, value: "{rest_amount}", oninput: move |e| rest_amount.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Description path" }
                            input { class: inp, value: "{rest_desc}", oninput: move |e| rest_desc.set(e.value()) }
                        }
                    }
                    div { class: "grid grid-cols-2 gap-3",
                        div {
                            label { class: lbl, "Id path (optional)" }
                            input { class: inp, placeholder: "id", value: "{rest_id}", oninput: move |e| rest_id.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Date format" }
                            input { class: inp, placeholder: "%Y-%m-%d", value: "{date_format}", oninput: move |e| date_format.set(e.value()) }
                        }
                    }
                    div { class: "grid grid-cols-3 gap-3",
                        div {
                            label { class: lbl, "Auth header (optional)" }
                            input { class: inp, placeholder: "Authorization", value: "{auth_header}", oninput: move |e| auth_header.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Value prefix" }
                            input { class: inp, placeholder: "Bearer ", value: "{auth_prefix}", oninput: move |e| auth_prefix.set(e.value()) }
                        }
                        div {
                            label { class: lbl, "Secret name (in [secrets])" }
                            input { class: inp, placeholder: "mybank_key", value: "{secret_ref}", oninput: move |e| secret_ref.set(e.value()) }
                        }
                    }
                }
            } else {
                div { class: "space-y-3",
                    div {
                        label { class: lbl, "Command" }
                        input { class: inp, placeholder: "/opt/omni/helpers/my-scraper", value: "{command}", oninput: move |e| command.set(e.value()) }
                    }
                    div {
                        label { class: lbl, "Args (space-separated)" }
                        input { class: inp, placeholder: "--since 30d", value: "{args}", oninput: move |e| args.set(e.value()) }
                    }
                }
            }

            div { class: "text-xs text-obsidian-text-muted",
                "Saved to the server's "
                span { class: "font-mono", "sources.toml" }
                " and applied live — new and changed sources start ticking immediately."
            }

            if let Some(e) = &*err.read() {
                div { class: "text-xs text-error", "{e}" }
            }

            div { class: "flex items-center gap-2",
                Button {
                    size: ButtonSize::Sm,
                    disabled: *saving.read(),
                    onclick: submit,
                    if *saving.read() { "Saving…" } else { "Save" }
                }
                Button {
                    variant: ButtonVariant::Ghost,
                    size: ButtonSize::Sm,
                    onclick: move |_| on_cancel.call(()),
                    "Cancel"
                }
            }
        }
    }
}
