//! The answering loop: find questions that arrived through sync, answer them, record what
//! happened. Sync is the only channel, since `surrealkv` locks the database to this process.
//! Runs inline, not spawned: `Retrievers` borrows the embedder and reranker from `main::run`.

use std::time::Duration;

use omni_me_core::assistant::chat_tidy;
use omni_me_core::assistant::conversation::{PendingQuestion, pending_questions};
use omni_me_core::assistant::scheduled::{self, ScheduledPrompt};
use omni_me_core::assistant::specialist::Specialist;
use omni_me_core::assistant::{
    Retrievers, Session, answer_payload, inbox, promotion, proposals, skipped_payload,
};
use omni_me_core::config::{Feature, ResolvedConfig};
use omni_me_core::db::Database;
use omni_me_core::events::{
    AnswerStop, AssistantProposalMadePayload, AssistantQuestionAskedPayload, EventWriter, NewEvent,
    ProposalDecision,
};
use omni_me_core::llm::LlmClient;
use omni_me_core::planning::{hub_trial, ritual, rituals};
use omni_me_core::sync::{PullEvent, PullScheduler};
use tokio::sync::broadcast::error::RecvError;

/// The floor under the pull-driven trigger.
///
/// Not redundant with [`PullEvent`]: a lagging receiver drops messages, a failed pull emits
/// nothing, and a question that landed during a restart was never announced.
const SWEEP_FLOOR: Duration = Duration::from_secs(30);

/// How often idle chats are looked at. The windows are days, so hourly is plenty.
const CHAT_TIDY_EVERY: Duration = Duration::from_secs(60 * 60);

/// How the loop ended.
pub enum Stopped {
    /// SIGINT / Ctrl-C.
    Interrupted,
}

/// Which model answers this question.
///
/// `scheduled` is set by the check-in and clear on anything a person typed, so it
/// separates a run nobody is waiting on from one where latency is the whole
/// experience. Roles A and B are split on exactly that, except the rituals, which the
/// interactive seat answers: ruling 135 (RULINGS.md).
fn client_for<'a>(
    interactive: &'a dyn LlmClient,
    batch: &'a dyn LlmClient,
    question: &AssistantQuestionAskedPayload,
) -> &'a dyn LlmClient {
    if on_interactive(question) {
        interactive
    } else {
        batch
    }
}

/// The seat choice [`client_for`] makes, for what else follows the seat.
fn on_interactive(question: &AssistantQuestionAskedPayload) -> bool {
    let ritual = question
        .prompt_name
        .as_deref()
        .is_some_and(rituals::is_ritual);
    !question.scheduled || ritual
}

/// Answer questions until interrupted.
pub struct Responder<'a> {
    pub db: &'a Database,
    pub config: &'a ResolvedConfig,
    pub llm: &'a dyn LlmClient,
    /// Answers questions nobody is waiting on. See [`client_for`].
    pub batch: &'a dyn LlmClient,
    /// Whether each seat may read other people's records (ruling 107).
    pub interactive_zero_retention: bool,
    pub batch_zero_retention: bool,
    pub writer: &'a EventWriter,
    pub retrievers: Retrievers<'a>,
    /// Questions older than this are closed without a model call. See
    /// [`Responder::adjudicate`].
    pub horizon: Duration,
    /// Read fresh before every planning answer (ruling 113).
    pub calendar: &'a dyn omni_me_core::calendar::sync::Refresh,
}

impl Responder<'_> {
    pub async fn run(&self, pulls: &PullScheduler) -> Stopped {
        let mut outcomes = pulls.subscribe();
        // Sweep once before waiting on anything: a question that arrived while
        // this process was down has no event left to announce it.
        self.sweep().await;

        // An interval, not a `sleep` inside the select. A fresh sleep restarts on
        // every loop, and the scheduler sends `Idle` after each 3 s pull, so the
        // 30 s branch never fired and the check-in never ran.
        let mut floor = tokio::time::interval(SWEEP_FLOOR);
        floor.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_tidy: Option<std::time::Instant> = None;

        loop {
            tokio::select! {
                received = outcomes.recv() => match received {
                    // Only `Applied` can have produced a new question — `Applying`
                    // fires before the fold, so the projection has not run yet.
                    Ok(PullEvent::Applied { .. }) => self.sweep().await,
                    Ok(_) => {}
                    Err(RecvError::Lagged(n)) => {
                        tracing::warn!(missed = n, "pull events lagged; sweeping anyway");
                        self.sweep().await;
                    }
                    Err(RecvError::Closed) => {
                        tracing::warn!("pull scheduler stopped; falling back to the interval");
                        // Not fatal, and not a reason to stop answering: the
                        // sweep reads the local database, which still holds
                        // whatever the last pull landed.
                        tokio::time::sleep(SWEEP_FLOOR).await;
                        self.sweep().await;
                    }
                },
                _ = floor.tick() => {
                    // Checked on the same tick as the sweep rather than on a timer
                    // of its own, so no second clock can disagree with this one about
                    // what day it is. Each prompt costs one indexed lookup of its last run.
                    self.maybe_run_scheduled().await;
                    self.maybe_tidy_chats(&mut last_tidy).await;
                    self.sweep().await;
                }
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("shutting down");
                    return Stopped::Interrupted;
                }
            }
        }
    }

    /// The shared config as it stands now, over the boot-time device layer.
    ///
    /// Re-read per tick because the shared layer arrives over sync: the boot
    /// snapshot never saw the check-in switched on. On a read error the boot
    /// snapshot stands rather than defaults, which would switch features off.
    async fn current_config(&self) -> ResolvedConfig {
        match omni_me_core::events::load_persisted(self.db).await {
            Ok(global) => ResolvedConfig::new(global, self.config.device.clone()),
            Err(e) => {
                tracing::warn!(error = %e, "could not re-read shared config; using the boot snapshot");
                self.config.clone()
            }
        }
    }

    /// Raise every scheduled prompt that is due.
    ///
    /// This authors ordinary questions and stops. The answering sweep picks them up like any
    /// other, so a scheduled prompt inherits the whole path: verbs, journal refusal, proposal
    /// gate, inbox, sync. Nothing here decides what the assistant may do, only that it may be asked.
    async fn maybe_run_scheduled(&self) {
        let config = self.current_config().await;
        for prompt in scheduled::prompts(&config) {
            if prompt.enabled {
                self.maybe_run(&prompt).await;
            }
        }
        self.maybe_run_morning_plan(&config).await;
        self.maybe_run_rituals(&config).await;
    }

    /// The evening shutdown, weekly plan and monthly review (ruling 98): due like any scheduled
    /// prompt, except on a day the ritual has off or once it has paused itself (99).
    async fn maybe_run_rituals(&self, config: &ResolvedConfig) {
        for prompt in rituals::prompts(config) {
            if !prompt.enabled {
                continue;
            }
            if !rituals::runs_today(&prompt) {
                continue;
            }
            // Due first: one indexed lookup, so a ritual that is not due costs no more. The
            // pause check reads its recent runs, and only matters once it would be raised.
            let last = match scheduled::last_run(self.db, prompt.name).await {
                Ok(last) => last,
                Err(e) => {
                    tracing::warn!(prompt = prompt.name, error = %e, "could not read the last run; skipping this tick");
                    continue;
                }
            };
            if !scheduled::is_due_now(&prompt, last) {
                continue;
            }
            match rituals::paused(self.db, prompt.name).await {
                Ok(false) => self.raise(&prompt).await,
                Ok(true) => {}
                Err(e) => {
                    tracing::warn!(prompt = prompt.name, error = %e, "could not read its runs; skipping this tick")
                }
            }
        }
    }

    /// The morning plan (ruling 98): due on his first activity, not at an hour, so it has its own
    /// due-check and is then raised like any scheduled prompt.
    async fn maybe_run_morning_plan(&self, config: &ResolvedConfig) {
        match ritual::draft_due_now(self.db, config).await {
            Ok(Some(_)) => self.raise(&ritual::as_prompt(config)).await,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %e, "could not check the morning plan; skipping this tick")
            }
        }
    }

    async fn maybe_run(&self, prompt: &ScheduledPrompt) {
        // Read fresh each tick rather than cached: the question is the record of
        // the last run, and it can arrive from another agent over sync.
        let last = match scheduled::last_run(self.db, prompt.name).await {
            Ok(last) => last,
            Err(e) => {
                // Not treated as "never ran": that would raise it on every tick
                // for as long as the error lasted.
                tracing::warn!(prompt = prompt.name, error = %e, "could not read the last run; skipping this tick");
                return;
            }
        };
        if !scheduled::is_due_now(prompt, last) {
            return;
        }
        self.raise(prompt).await;
    }

    /// Author the prompt's question, then tidy its earlier threads.
    async fn raise(&self, prompt: &ScheduledPrompt) {
        if prompt.name == rituals::WEEKLY {
            self.record_hub_trial_week().await;
        }
        let thread_id = ulid::Ulid::new().to_string();
        let message_id = ulid::Ulid::new().to_string();
        let payload = AssistantQuestionAskedPayload {
            thread_id: thread_id.clone(),
            message_id: message_id.clone(),
            text: prompt.text.clone(),
            title: Some(prompt.title.to_string()),
            scheduled: true,
            prompt_name: Some(prompt.name.to_string()),
        };

        tracing::info!(prompt = prompt.name, thread = %thread_id, hour = prompt.hour, "raising a scheduled prompt");
        match NewEvent::assistant_question_asked(self.writer.device_id(), &payload) {
            Ok(event) => match self.writer.append_new(event).await {
                Ok(_) => self.tidy_scheduled(prompt, &thread_id).await,
                // A refusal here is the feature guard doing its job — `feature.llm`
                // went off between the config snapshot and now.
                Err(e) => {
                    tracing::warn!(prompt = prompt.name, error = %e, "scheduled prompt refused")
                }
            },
            Err(e) => {
                tracing::error!(prompt = prompt.name, error = %e, "could not build the scheduled question")
            }
        }
    }

    /// The hub items this weekly plan lists, before it is raised (ruling 92). A failure costs
    /// the trial one week's record and never the weekly plan.
    async fn record_hub_trial_week(&self) {
        let config = self.current_config().await;
        let device_id = self.writer.device_id().to_string();
        match hub_trial::week_event(self.db, &config, &device_id).await {
            Ok(Some(event)) => {
                if let Err(e) = self.writer.append_new(event).await {
                    tracing::warn!(error = %e, "could not record the hub trial week");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "could not read the hub trial week"),
        }
    }

    /// Archive the prompt's earlier threads and delete those past its window, so a
    /// daily question does not fill the chat list. See `scheduled::plan_housekeeping`.
    async fn tidy_scheduled(&self, prompt: &ScheduledPrompt, current: &str) {
        let threads = match scheduled::threads(self.db, prompt.name).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(prompt = prompt.name, error = %e, "could not read its threads; not tidying");
                return;
            }
        };
        let (plan, events) = scheduled::housekeeping_events(
            &threads,
            current,
            prompt.keep_days,
            self.writer.device_id(),
        );
        for event in events {
            let id = event.aggregate_id.clone();
            if let Err(e) = self.writer.append_new(event).await {
                tracing::warn!(prompt = prompt.name, thread = %id, error = %e, "could not tidy a scheduled thread");
            }
        }
        if !plan.archive.is_empty() || !plan.delete.is_empty() {
            tracing::info!(
                prompt = prompt.name,
                archived = plan.archive.len(),
                deleted = plan.delete.len(),
                "tidied earlier scheduled threads"
            );
        }
    }

    /// Archive idle chats and delete long-archived ones, at most hourly: the
    /// windows are in days. See `chat_tidy::plan`.
    async fn maybe_tidy_chats(&self, last: &mut Option<std::time::Instant>) {
        if last.is_some_and(|t| t.elapsed() < CHAT_TIDY_EVERY) {
            return;
        }
        *last = Some(std::time::Instant::now());
        let threads = match chat_tidy::chat_threads(self.db).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "could not read chats; not tidying");
                return;
            }
        };
        let config = self.current_config().await;
        let (plan, events) = chat_tidy::tidy_now(&threads, &config, self.writer.device_id());
        for event in events {
            let id = event.aggregate_id.clone();
            if let Err(e) = self.writer.append_new(event).await {
                tracing::warn!(thread = %id, error = %e, "could not tidy a chat");
            }
        }
        if !plan.is_empty() {
            tracing::info!(
                archived = plan.archive.len(),
                deleted = plan.delete.len(),
                "tidied idle chats"
            );
        }
    }

    /// Answer everything waiting, oldest first.
    ///
    /// Strictly one at a time. One question is several model calls, and on
    /// a rate-capped endpoint concurrency turns a backlog into a wall of 429s
    /// that the scorecard would read as the model failing. `LLM_MIN_INTERVAL_MS`
    /// exists for the same reason and does not cover this one: it spaces requests
    /// within a run, not runs against each other.
    async fn sweep(&self) {
        // Checked per sweep rather than once at startup: the switch is shared
        // config and arrives over sync like anything else, so an agent that read
        // it once would keep answering after the user turned the feature off on
        // their phone. The writer would refuse the append — but only after the
        // model call had been paid for.
        let config = self.current_config().await;
        if !config.enabled(Feature::Llm) {
            return;
        }

        let pending = match pending_questions(self.db).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "could not read pending questions");
                return;
            }
        };
        if pending.is_empty() {
            return;
        }
        tracing::info!(waiting = pending.len(), "questions waiting");

        for question in pending {
            self.adjudicate(&config, question).await;
        }
    }

    /// Decide one question's fate, and record it either way.
    ///
    /// Every path here ends in an appended answer event. A question with no
    /// terminal event is indistinguishable from one still being worked on, so
    /// dropping one silently leaves a spinner on the user's phone forever — which
    /// is the failure this whole event pair is shaped to prevent.
    async fn adjudicate(&self, config: &ResolvedConfig, pending: PendingQuestion) {
        let age = pending.age();
        let PendingQuestion {
            question, history, ..
        } = pending;
        let message_id = ulid::Ulid::new().to_string();

        // The horizon is a spend control, not tidiness. An agent that was down
        // for a day comes back to every question asked in the meantime — most of
        // which the user has since re-asked, given up on, or answered themselves.
        // Paying for all of them is the default behaviour, and it is the wrong one.
        if age > self.horizon {
            tracing::info!(
                thread = %question.thread_id,
                message_id = %question.message_id,
                age_secs = age.as_secs(),
                "too old to answer; closing it as stale"
            );
            let payload = skipped_payload(
                &question,
                &message_id,
                AnswerStop::Stale,
                format!(
                    "asked {}m ago, past the {}m answering horizon",
                    age.as_secs() / 60,
                    self.horizon.as_secs() / 60
                ),
            );
            self.append(&payload.thread_id, || {
                NewEvent::assistant_answer_given(self.writer.device_id(), &payload)
            })
            .await;
            return;
        }

        let llm = client_for(self.llm, self.batch, &question);
        let session = match Session::new(self.db, config, llm) {
            // The rituals are planning by definition, so they skip the router (ruling 112).
            Ok(s)
                if question
                    .prompt_name
                    .as_deref()
                    .is_some_and(rituals::is_ritual) =>
            {
                s.with_specialist(Specialist::Planning)
            }
            Ok(s) => s.with_specialists(),
            Err(e) => {
                // A session that cannot even be built is a configuration fault,
                // not a model failure — but the question still gets closed, with
                // the reason attached, rather than left hanging.
                tracing::warn!(error = %e, "cannot answer; closing the question");
                let payload =
                    skipped_payload(&question, &message_id, AnswerStop::Failed, e.to_string());
                self.append(&payload.thread_id, || {
                    NewEvent::assistant_answer_given(self.writer.device_id(), &payload)
                })
                .await;
                return;
            }
        };
        let zero_retention = if on_interactive(&question) {
            self.interactive_zero_retention
        } else {
            self.batch_zero_retention
        };
        let session = session
            .with_calendar_refresh(self.calendar)
            .with_people(zero_retention);
        let session = match self.retrievers.semantic {
            Some(s) => session.with_semantic_search(s),
            None => session,
        };
        let session = match self.retrievers.reranker {
            Some(r) => session.with_reranker(r),
            None => session,
        };

        tracing::info!(
            thread = %question.thread_id,
            message_id = %question.message_id,
            prior_turns = history.len(),
            "answering"
        );
        let outcome = session.ask_with_history(&history, &question.text).await;
        tracing::info!(
            thread = %question.thread_id,
            verbs = ?outcome.verbs(),
            stopped = ?outcome.stopped,
            elapsed_ms = outcome.elapsed.as_millis(),
            prompt_tokens = outcome.usage.prompt_tokens,
            completion_tokens = outcome.usage.completion_tokens,
            reasoning_tokens = outcome.usage.reasoning_tokens,
            "answered"
        );

        let payload = answer_payload(
            &question,
            &message_id,
            Some(llm.model_name().to_string()),
            &outcome,
        );

        // The answer and the proposals it made go out in one batch. Split
        // apart, an answer that lands while its proposals do not reads as "I have
        // suggested creating that note" over an empty inbox — the user is told
        // about a decision they cannot find. Derived from the trace rather than
        // from the prose, so nothing here can invent one; see
        // `assistant::answer::proposals`.
        let proposed = proposals(config, &outcome);
        if !proposed.is_empty() {
            tracing::info!(
                thread = %question.thread_id,
                proposals = proposed.len(),
                actions = ?proposed.iter().map(|p| p.action.as_str()).collect::<Vec<_>>(),
                "proposals made; waiting on the user"
            );
        }

        let mut events = Vec::with_capacity(1 + proposed.len());
        let mut proposed_ids: Vec<String> = Vec::with_capacity(proposed.len());
        match NewEvent::assistant_answer_given(self.writer.device_id(), &payload) {
            Ok(e) => events.push(e),
            Err(e) => {
                tracing::error!(thread = %payload.thread_id, error = %e, "could not build the answer event");
                return;
            }
        }
        for action in &proposed {
            let proposal_id = ulid::Ulid::new().to_string();
            let made = AssistantProposalMadePayload {
                proposal_id: proposal_id.clone(),
                thread_id: question.thread_id.clone(),
                message_id: message_id.clone(),
                action: action.action.clone(),
                args: action.args.clone(),
                rationale: action.rationale.clone(),
                reversible: action.reversible,
            };
            match NewEvent::assistant_proposal_made(self.writer.device_id(), &made) {
                Ok(e) => {
                    events.push(e);
                    proposed_ids.push(proposal_id);
                }
                Err(e) => {
                    // Drop the proposal, keep the answer. The reverse — refusing
                    // to record the answer — would leave the question pending and
                    // re-answered on every sweep, which costs money and fixes
                    // nothing.
                    tracing::error!(
                        thread = %payload.thread_id,
                        action = %action.action,
                        error = %e,
                        "could not build a proposal event; recording the answer without it"
                    );
                }
            }
        }
        self.append_batch(&payload.thread_id, events).await;

        // Autonomy is applied after the batch has landed, never folded into
        // it. A granted action still produces a real proposal first, so the log
        // reads identically whether a person approved it or a standing grant did
        // — same proposal, same decision event, same audit trail. Collapsing the
        // two into a direct write would save an event and lose the only record
        // that says what was carried out and under whose authority.
        for proposal_id in proposed_ids {
            self.maybe_auto_approve(config, &proposal_id).await;
        }
    }

    /// Carry out a proposal the user has already granted standing permission for.
    ///
    /// Nothing here re-implements approval: it calls the same `inbox::decide` the
    /// phone does, so the reversibility rule, the argument re-validation and the
    /// one-batch atomicity all apply unchanged.
    async fn maybe_auto_approve(&self, config: &ResolvedConfig, proposal_id: &str) {
        let Ok(Some(proposal)) = inbox::get(self.db, proposal_id).await else {
            return;
        };
        match promotion::is_autonomous(self.db, config, &proposal.action).await {
            Ok(false) => return,
            Ok(true) => {}
            Err(e) => {
                // Fail closed: an unreadable grant leaves the proposal waiting for
                // a person, which is the safe direction of every doubt here.
                tracing::warn!(error = %e, "could not read autonomy; leaving it for approval");
                return;
            }
        }

        tracing::info!(
            proposal_id = %proposal_id,
            action = %proposal.action,
            "carrying out a granted action without asking"
        );
        if let Err(e) = inbox::decide(
            self.db,
            config,
            self.writer,
            proposal_id,
            ProposalDecision::Approved,
            Some("Carried out under a standing grant.".to_string()),
        )
        .await
        {
            // Left pending rather than retried. The user sees it in the inbox and
            // can decide by hand, which beats a loop against a failing write.
            tracing::warn!(error = %e, "could not carry it out; leaving it for approval");
        }
    }

    /// Append one run's events, reporting rather than propagating a failure.
    ///
    /// Nothing upstream can do anything useful with an error here: the model call
    /// is already paid for, and refusing to keep running would take the agent down
    /// over one unwritable answer. A refusal is also a legitimate outcome —
    /// `feature.llm` going off between the sweep's check and this append is
    /// exactly the guard doing its job.
    async fn append_batch(&self, thread_id: &str, events: Vec<NewEvent>) {
        let count = events.len();
        match self.writer.append_batch(events).await {
            Ok(stored) => tracing::info!(
                thread = %thread_id,
                events = count,
                first_event_id = stored.first().map(|e| e.id.as_str()).unwrap_or("-"),
                "answer appended; the pusher should carry it shortly"
            ),
            Err(e) => tracing::warn!(thread = %thread_id, error = %e, "answer refused"),
        }
    }

    /// Append one answer, reporting rather than propagating a failure.
    ///
    /// Nothing upstream can do anything useful with an error here: the model call
    /// is already paid for, and refusing to keep running would take the agent
    /// down over one unwritable answer. A refusal is also a legitimate outcome —
    /// `feature.llm` going off between the sweep's check and this append is
    /// exactly the guard doing its job.
    async fn append(
        &self,
        thread_id: &str,
        build: impl FnOnce() -> Result<NewEvent, serde_json::Error>,
    ) {
        let event = match build() {
            Ok(e) => e,
            Err(e) => {
                tracing::error!(thread = %thread_id, error = %e, "could not build the answer event");
                return;
            }
        };
        match self.writer.append_new(event).await {
            Ok(stored) => tracing::info!(
                thread = %thread_id,
                event_id = %stored.id,
                "answer appended; the pusher should carry it shortly"
            ),
            Err(e) => tracing::warn!(thread = %thread_id, error = %e, "answer refused"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_me_core::llm::OpenAiCompatClient;

    fn client(model: &str) -> OpenAiCompatClient {
        OpenAiCompatClient::new("http://localhost:1/v1", model, String::new())
    }

    fn question(scheduled: bool) -> AssistantQuestionAskedPayload {
        AssistantQuestionAskedPayload {
            thread_id: "t".into(),
            message_id: "m".into(),
            text: "how did this week go".into(),
            title: None,
            scheduled,
            prompt_name: None,
        }
    }

    #[test]
    fn a_scheduled_question_is_answered_by_the_batch_model() {
        let (fast, good) = (client("role-a"), client("role-b"));
        let picked = client_for(&fast, &good, &question(true));
        assert_eq!(picked.model_name(), "role-b");
    }

    #[test]
    fn a_ritual_is_answered_by_the_interactive_model() {
        let (fast, good) = (client("role-a"), client("role-b"));
        let mut q = question(true);
        q.prompt_name = Some(rituals::WEEKLY.into());
        assert_eq!(client_for(&fast, &good, &q).model_name(), "role-a");
    }

    #[test]
    fn a_question_someone_typed_is_answered_by_the_interactive_model() {
        let (fast, good) = (client("role-a"), client("role-b"));
        let picked = client_for(&fast, &good, &question(false));
        assert_eq!(picked.model_name(), "role-a");
    }
}
