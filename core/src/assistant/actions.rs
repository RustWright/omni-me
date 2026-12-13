//! The action catalog: what the assistant is allowed to propose.
//!
//! The write-side twin of [`super::catalog`], a separate table because readable and writable are
//! different permissions (the journal is both readable and never writable). In code, where the
//! event constructors live. The journal is never proposable, ruling 1 (RULINGS.md):
//! [`NEVER_PROPOSABLE`] and its test make that a reviewable decision, not an absent entry.

use serde_json::{Value, json};

use crate::config::{Feature, ResolvedConfig};
use crate::events::{EventType, NewEvent, Tag, TransactionRecordedPayload};

/// How much an action may do without being asked about.
///
/// One variant, and that is the point: every route to a write in this build ends
/// at a human. Promotion — approval-rate evidence turning into a standing grant —
/// adds the second variant and the grant events behind it, and
/// [`every_action_always_asks`] is what stops autonomy arriving as a side effect
/// of someone adding an action type in the meantime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Autonomy {
    /// Propose, and change nothing until a person accepts.
    AlwaysAsk,
}

/// Which action this is, for the one place that branches on it.
///
/// Per-kind branching exists only in [`build_events`], mirroring how the
/// auto-import sources converge on a single `build_one`. Everything else about an
/// action is data on [`ActionType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    NoteCreate,
    NoteAppend,
    NoteRevise,
    NoteRename,
    BeliefRecord,
    BeliefSupersede,
    RoutineCreate,
    RoutineAddItem,
    RoutineModifyItem,
    RoutineComplete,
    RoutineSkip,
    TransactionRecord,
    TransactionCategorize,
    TransactionTag,
    TransactionUpdate,
    TransactionClear,
    TaskCreate,
    TaskUpdate,
    TaskComplete,
    TaskDrop,
    ProjectCreate,
    ProjectClose,
    PlanSet,
    GoalSet,
    BlockWhy,
    CalendarAnswer,
    PersonFact,
}

/// Where an argument's value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamSource {
    /// The model supplies it in the `propose` call.
    Model,
    /// The system fills it from the run's trace — the records the assistant
    /// actually opened while reaching this conclusion.
    ///
    /// Never model-authored: a citation counts only if the record was demonstrably in hand.
    /// The guarantee is an overwrite, not a refusal: [`validate_args`] accepts a value (a stored
    /// proposal legitimately has one), and `answer::proposals` writes the trace over it. Removing
    /// that insert would silently hand the model its own citations.
    EvidenceFromTrace,
    /// The system fills it at approval, from the record being changed.
    ///
    /// For `note.revise`, whose finished body exists only once the anchor resolves against the note
    /// at approval. As with [`ParamSource::EvidenceFromTrace`], validation accepts a value and
    /// `inbox::resolve_args` overwrites it. Never `required`: the model's call lacks it.
    ResolvedAtApproval,
}

/// What an argument's JSON value looks like.
///
/// Separate from [`ParamSource`] because the two answer different questions —
/// source is *who writes it*, shape is *what it looks like* — and an argument
/// varies on both independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamShape {
    /// One string. Every model-supplied argument was this until batching.
    Text,
    /// A list of strings, each held to the same `max_chars` and the same
    /// validator a single [`ParamShape::Text`] argument would be.
    ///
    /// The count bound is part of the shape, not decoration. One approval
    /// authors one event per element, and a card the user cannot check against
    /// reality is not an approval — it is a rubber stamp with a number on it.
    TextList { max_items: usize },
    /// A list of `{kind, id}` objects. Only [`ParamSource::EvidenceFromTrace`]
    /// carries this, and the system writes it.
    Records,
}

/// A domain parser an argument must satisfy, returning its own error text.
///
/// Named because it appears on the field, on the builder and in every entry that
/// uses one — and because the signature is the contract: take the raw string,
/// return the domain's message, never a rewritten one.
pub type ParamValidator = fn(&str) -> Result<(), String>;

/// One argument an action takes.
///
/// Declared as data rather than as a raw JSON schema because two readers need it
/// in different shapes: `describe_type` renders it as prose for the model, and
/// [`validate_args`] checks a proposal against it. A hand-written schema plus a
/// hand-written validator is two places to disagree.
#[derive(Debug, Clone, Copy)]
pub struct ActionParam {
    pub key: &'static str,
    pub required: bool,
    pub description: &'static str,
    /// Hard ceiling on a string argument. Not politeness: an argument is model
    /// output that may carry text lifted out of a record, it is stored in an
    /// event, and every event syncs to the phone.
    pub max_chars: usize,
    /// When set, the value must be one of these exactly.
    ///
    /// Used where a free string would invite false precision — a model asked for
    /// a numeric confidence will happily produce `0.87` with no calibration
    /// behind it, while a three-way choice is both what it can actually
    /// distinguish and what a person can act on.
    pub allowed: Option<&'static [&'static str]>,
    /// A domain parser the value must satisfy, returning its own error message.
    ///
    /// Used instead of [`ActionParam::allowed`] wherever the domain owns a parser (`custom:N`
    /// frequencies), so the rule has one definition rather than a silently drifting copy.
    pub validator: Option<ParamValidator>,
    /// Keep the value's leading and trailing whitespace instead of trimming it.
    ///
    /// For an anchored splice the whitespace is the edit; a trimmed replacement can equal the text
    /// it replaces, apply cleanly, change nothing and report success.
    pub verbatim: bool,
    pub source: ParamSource,
    /// What the value looks like. Rendered to the model by `describe_type`,
    /// which is the only way it can learn that an argument takes a list —
    /// nothing else in the registry is typed, so leaving this out of the
    /// rendering costs a turn per wrong guess.
    pub shape: ParamShape,
}

impl ActionParam {
    /// A plain text argument the model supplies.
    pub const fn text(key: &'static str, description: &'static str, max_chars: usize) -> Self {
        ActionParam {
            key,
            required: true,
            description,
            max_chars,
            allowed: None,
            validator: None,
            verbatim: false,
            source: ParamSource::Model,
            shape: ParamShape::Text,
        }
    }

    /// A list of plain text arguments, each checked exactly as a
    /// [`ActionParam::text`] of the same `max_chars` would be.
    ///
    /// A batch is one decision: only identity varies, the day, routine and evidence are shared.
    /// Never use it to span two days or routines; with no partial approval, half-agreement has
    /// no outcome.
    pub const fn list(
        key: &'static str,
        description: &'static str,
        max_chars: usize,
        max_items: usize,
    ) -> Self {
        ActionParam {
            key,
            required: true,
            description,
            max_chars,
            allowed: None,
            validator: None,
            verbatim: false,
            source: ParamSource::Model,
            shape: ParamShape::TextList { max_items },
        }
    }

    /// A value the system resolves at approval. See
    /// [`ParamSource::ResolvedAtApproval`].
    ///
    /// Bounded like every argument, since arguments are stored in synced events. `verbatim` is
    /// inert today ([`validate_args`] branches first), set so that removing the branch cannot
    /// start trimming every note's trailing newline.
    pub const fn resolved(key: &'static str, description: &'static str, max_chars: usize) -> Self {
        ActionParam {
            key,
            required: false,
            description,
            max_chars,
            allowed: None,
            validator: None,
            verbatim: true,
            source: ParamSource::ResolvedAtApproval,
            shape: ParamShape::Text,
        }
    }

    pub const fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Keep the value's surrounding whitespace. See [`ActionParam::verbatim`].
    pub const fn verbatim(mut self) -> Self {
        self.verbatim = true;
        self
    }

    pub const fn one_of(mut self, allowed: &'static [&'static str]) -> Self {
        self.allowed = Some(allowed);
        self
    }

    /// Validate with the domain's own parser. See [`ActionParam::validator`].
    pub const fn checked_by(mut self, validator: ParamValidator) -> Self {
        self.validator = Some(validator);
        self
    }

    /// The records this run opened, filled in by the system. See
    /// [`ParamSource::EvidenceFromTrace`].
    pub const fn evidence(key: &'static str, description: &'static str) -> Self {
        ActionParam {
            key,
            required: false,
            description,
            max_chars: 0,
            allowed: None,
            validator: None,
            verbatim: false,
            source: ParamSource::EvidenceFromTrace,
            shape: ParamShape::Records,
        }
    }

    pub fn is_model_supplied(&self) -> bool {
        self.source == ParamSource::Model
    }
}

/// One thing the assistant may offer to do.
#[derive(Debug, Clone, Copy)]
pub struct ActionType {
    /// What the model calls it. `{type}.{operation}`, so the list stays readable
    /// as it grows and an action's target is obvious without a lookup.
    pub name: &'static str,
    pub kind: ActionKind,
    /// Off means the action is absent from the proposable list entirely, rather
    /// than present and refusing — a disabled feature should not look like a
    /// broken one. Same rule as [`super::catalog::CatalogEntry::feature`].
    pub feature: Feature,
    /// What it does, as the model reads it.
    pub description: &'static str,
    pub params: &'static [ActionParam],
    /// The event types approving this action authors.
    ///
    /// Declared as well as built so the journal guard can be checked against a
    /// list rather than by running every action, and
    /// [`declared_events_match_what_is_built`] then holds the declaration to what
    /// [`build_events`] actually does. Either check alone is weak: the first
    /// trusts a comment, the second needs a fixture per action.
    pub produces: &'static [EventType],
    /// Whether the effect can be undone from the log alone. Declared from the day
    /// the action is defined, per `docs/src/assistant.md` § "Reversibility,
    /// precisely" — the predicate is the destination of the whole permission
    /// model, so it cannot be retrofitted onto a hundred action types later.
    pub reversible: bool,
    /// Why it got that answer, in one sentence. Recorded because the three rules
    /// are easy to agree with and hard to apply, and a future entry copying a
    /// neighbour's `true` without re-running them is the failure this prevents.
    pub reversibility: &'static str,
    pub autonomy: Autonomy,
    /// When the assistant may raise this at all.
    pub trigger: Trigger,
}

/// What makes an action eligible to be proposed.
///
/// [`Trigger::OnRequest`] is prompt-enforced, not code-enforced; the approval gate is what is
/// structural, so the trigger governs how many cards appear, never what enters the log. One
/// variant by ruling 4 (RULINGS.md); an enum because wider policies are deferred, not dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Raise it only when the conversation is explicitly asking for it.
    OnRequest,
}

/// Event types no action may author, whatever else changes.
///
/// See this module's note. The four journal events are listed individually
/// rather than matched by prefix so that a fifth one added later fails
/// [`no_action_touches_the_journal`] instead of being caught by a pattern nobody
/// re-reads.
pub const NEVER_PROPOSABLE: &[EventType] = &[
    EventType::JournalEntryCreated,
    EventType::JournalEntryUpdated,
    EventType::JournalEntryClosed,
    EventType::JournalEntryReopened,
];

const NOTE_CREATE: ActionType = ActionType {
    name: "note.create",
    kind: ActionKind::NoteCreate,
    feature: Feature::Notes,
    description: "Create a new note. Use this to capture something the user asked to be \
                  written down, or a summary they asked you to keep.",
    params: &[
        ActionParam::text(
            "title",
            "Short title for the note, as it will appear in their list.",
            200,
        ),
        ActionParam::text(
            "body",
            "The note's content, in markdown. Write it as the user would want to read it \
             later, not as a reply to them.",
            20_000,
        ),
    ],
    produces: &[EventType::GenericNoteCreated],
    // Rule 1: the log holds the create, so deleting the note restores the prior
    // state. Rule 2: nothing leaves the log. Rule 3: a note the user has not
    // opened has not been observed by anyone.
    reversible: true,
    reversibility: "Creating a note is undone by deleting it; nothing leaves the event log.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Adding to the end of a note the user already has.
///
/// Append, not rewrite (`note.update` was rejected by ruling 9 (RULINGS.md)): a model reproducing
/// the whole body can silently reword it. Never the journal: ruling 1 (RULINGS.md).
const NOTE_APPEND: ActionType = ActionType {
    name: "note.append",
    kind: ActionKind::NoteAppend,
    feature: Feature::Notes,
    description: "Add text to the end of a note that already exists. Use this to add to \
                  something rather than replace it — what is already in the note stays, and \
                  you do not need to repeat any of it. Send only the new text.",
    params: &[
        ActionParam::text(
            "note_id",
            "Identity of the note to add to, from having read it.",
            64,
        ),
        ActionParam::text(
            "added_text",
            "Only the new text, in markdown. It is placed after what is already there, \
             separated by a blank line. Do not repeat the existing note.",
            20_000,
        ),
    ],
    produces: &[EventType::GenericNoteAppended],
    // Rule 1: the added text is derivable from the log, so removing it restores
    // the prior body. Rule 2: nothing leaves the log. Rule 3: text added to a
    // note the user has not reopened has not been observed.
    reversible: true,
    reversibility: "The added text is in the log, so the note's previous body can be restored.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Changing text in the middle of a note the user already has.
///
/// Under ruling 9 (RULINGS.md) the model sends only the region it touched, and the system
/// splices it at approval, so nothing that could reword a paragraph sees the untouched ones.
/// The anchor is text, since an offset into a rewritten body points elsewhere. Never move
/// resolution into the projection: devices fold in different orders, so an anchor could match
/// on one and miss on another, forever. The log holds the outcome. Last-write-wins is inherited.
const NOTE_REVISE: ActionType = ActionType {
    name: "note.revise",
    kind: ActionKind::NoteRevise,
    feature: Feature::Notes,
    description: "Change text inside a note that already exists, rather than adding to the end. \
                  Give the exact text to find and what to put in its place. The text you give \
                  must appear once and only once in the note, or the change will not be applied.",
    params: &[
        ActionParam::text(
            "note_id",
            "Identity of the note to change, from having read it.",
            64,
        ),
        // The description carries the whole accuracy burden of this action.
        // The match is exact and unique or it is refused, so a paraphrase of what
        // the model *remembers* reading is the failure mode to expect, and the
        // only place to head it off is here.
        ActionParam::text(
            "find",
            "The exact text to replace, copied character for character from the note you read, \
             including punctuation, capitalisation and line breaks. Give enough of it to appear \
             only once in the note. Do not paraphrase it and do not tidy it up: if it does not \
             match exactly, nothing is changed.",
            20_000,
        )
        .verbatim(),
        ActionParam::text(
            "replace",
            "What to put in its place, in markdown. Leave it out to delete the text instead. \
             Indentation matters: markdown uses it for nesting.",
            20_000,
        )
        .optional()
        .verbatim(),
        // Bounded well above any real note rather than at a note's own limits:
        // a note has no aggregate size cap (the editor imposes none and appends
        // accumulate), so a ceiling anywhere near one would refuse the approval
        // of a long note that was never anyone's mistake.
        ActionParam::resolved(
            "raw_text",
            "Filled in automatically when the user approves, by finding your text in the note as \
             it stands then. You cannot set it.",
            200_000,
        ),
    ],
    produces: &[EventType::GenericNoteUpdated],
    // Rule 1: the replaced text is in the log — the proposal carries it — and the
    // body before the change replays from the note's own earlier events, so the
    // prior state is recoverable. Rule 2: nothing leaves the log. Rule 3: a change
    // to a note the user has not reopened has not been observed.
    reversible: true,
    reversibility: "The replaced text is in the log, so the note's previous body can be restored.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Retitling a note. Independent of [`NOTE_APPEND`] — the event already existed.
const NOTE_RENAME: ActionType = ActionType {
    name: "note.rename",
    kind: ActionKind::NoteRename,
    feature: Feature::Notes,
    description: "Change a note's title. The body is untouched. Use this when the title no \
                  longer describes what the note has become.",
    params: &[
        ActionParam::text(
            "note_id",
            "Identity of the note to retitle, from having read it.",
            64,
        ),
        ActionParam::text(
            "title",
            "The new title, as it will appear in their list.",
            200,
        ),
    ],
    produces: &[EventType::GenericNoteRenamed],
    reversible: true,
    reversibility: "The previous title is in the log, so a rename can be reversed.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// The three confidence levels, as the model must spell them.
///
/// Three words rather than a number, and that is the decision. A model asked
/// for a numeric confidence returns something like `0.87` with no calibration
/// behind it — precision the value does not have, which then reads as rigour to
/// whoever sees it. Three levels are what a model can actually distinguish and
/// what a person can act on.
pub const CONFIDENCE_LEVELS: &[&str] = &["low", "medium", "high"];

const BELIEF_RECORD: ActionType = ActionType {
    name: "belief.record",
    kind: ActionKind::BeliefRecord,
    feature: Feature::Llm,
    description: "Record a lasting conclusion about the user — a pattern that holds over time, \
                  such as how they tend to work or where they consistently misjudge something. \
                  ⚠️ Only when they have asked you to draw a conclusion. Never volunteer one. \
                  A fact belongs in a note; this is for patterns you could defend from the \
                  records you have read. Never about anyone else: only the user's own patterns.",
    params: &[
        ActionParam::text(
            "statement",
            "The conclusion, in one sentence, written about the user in the second person. \
             State what holds, not the reasoning that got you there.",
            500,
        ),
        ActionParam::text(
            "confidence",
            "How well the records you read support this: low, medium, or high.",
            10,
        )
        .one_of(CONFIDENCE_LEVELS),
        ActionParam::text(
            "review_after",
            "When this should be re-examined, as YYYY-MM-DD. Choose by how fast the subject \
             changes, not by a default.",
            10,
        )
        .optional()
        // The sibling of the completion dates, and checked the same way. Here an
        // odd spelling would not corrupt anything — `is_due_for_review` parses
        // the loose form too — but one spelling across the app is what stops the
        // next date field deciding for itself.
        .checked_by(valid_future_date),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::BeliefRecorded],
    // Rule 1: the log holds the record, so superseding restores the prior state.
    // Rule 2: nothing leaves the log. Rule 3: a belief the user has not read has
    // not been observed — and they see it at the approval gate regardless.
    reversible: true,
    reversibility: "A belief is undone by superseding it; the log keeps both, and nothing \
                    leaves the system.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

const BELIEF_SUPERSEDE: ActionType = ActionType {
    name: "belief.supersede",
    kind: ActionKind::BeliefSupersede,
    feature: Feature::Llm,
    description: "Retire a belief that no longer holds. Use when what you have read contradicts \
                  something previously recorded. The old belief stays in the history with the \
                  reason it was retired.",
    params: &[
        ActionParam::text(
            "belief_id",
            "Identity of the belief to retire, from a search or list of beliefs.",
            64,
        ),
        ActionParam::text(
            "reason",
            "One sentence on what changed, for the user reading this later.",
            500,
        ),
    ],
    produces: &[EventType::BeliefSuperseded],
    reversible: true,
    reversibility: "Superseding only marks the belief retired; the statement and its evidence \
                    stay in the log.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Where a new group or item is placed in its list.
///
/// The model is not asked for a position, and that is deliberate. `order`
/// is meaningful only relative to a list the model cannot see, and a number
/// guessed against an unknown list is worse than a predictable one. This sorts
/// last; the user reorders on a screen built for it.
const APPEND_ORDER: u32 = 10_000;

/// Ceiling on a routine item's estimated duration, in minutes.
///
/// A day, because a routine item longer than that is not a habit — the same
/// reasoning that caps `Frequency::Custom` at monthly.
const MAX_ITEM_MINUTES: u32 = 1_440;

/// One step of a new routine, `name, minutes`: the minutes follow the last comma.
fn parse_step(value: &str) -> Result<(String, u32), String> {
    let (name, mins) = value
        .rsplit_once(',')
        .ok_or_else(|| format!("step {value:?} needs `name, minutes`"))?;
    let name = name.trim();
    let mins = mins.trim().trim_end_matches("min").trim();
    let mins: u32 = mins
        .parse()
        .map_err(|_| format!("step {value:?}: minutes must be a whole number"))?;
    if name.is_empty() {
        return Err(format!("step {value:?} has no name"));
    }
    Ok((name.to_string(), mins))
}

fn valid_step(value: &str) -> Result<(), String> {
    parse_step(value).map(|_| ())
}

fn valid_frequency(value: &str) -> Result<(), String> {
    value
        .parse::<crate::routines::Frequency>()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn valid_minutes(value: &str) -> Result<(), String> {
    match value.parse::<u32>() {
        Ok(n) if n <= MAX_ITEM_MINUTES => Ok(()),
        Ok(_) => Err(format!("must be at most {MAX_ITEM_MINUTES} minutes")),
        Err(_) => Err("must be a whole number of minutes".to_string()),
    }
}

const ROUTINE_CREATE: ActionType = ActionType {
    name: "routine.create",
    kind: ActionKind::RoutineCreate,
    feature: Feature::Routines,
    description: "Create a new routine — a group of things the user does together on a \
                  repeating schedule — with its steps, in one proposal. When the user asks \
                  you to build a routine, propose it this way rather than describing it \
                  first; they accept or decline it in their inbox.",
    params: &[
        ActionParam::text(
            "name",
            "What the user would call this routine, e.g. \"Morning\" or \"Weekly reset\".",
            120,
        ),
        ActionParam::text(
            "frequency",
            "How often it repeats: daily, weekly, biweekly, monthly, or `custom:N` for \
             every N days (N between 2 and 31).",
            32,
        )
        .checked_by(valid_frequency),
        ActionParam::list(
            "steps",
            "The routine's steps in order, each as `name, minutes`, e.g. \"Stretch, 10\". \
             Leave out to create an empty routine.",
            160,
            BATCH_LIMIT,
        )
        .optional()
        .checked_by(valid_step),
    ],
    produces: &[EventType::RoutineGroupCreated, EventType::RoutineItemAdded],
    // Rule 1: the log holds the create, and removal is a soft delete. Rule 2:
    // nothing leaves the log. Rule 3: an unopened routine has been observed by
    // nobody.
    reversible: true,
    reversibility: "A routine is undone by removing it, which is a soft delete the log keeps.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

const ROUTINE_ADD_ITEM: ActionType = ActionType {
    name: "routine.add_item",
    kind: ActionKind::RoutineAddItem,
    feature: Feature::Routines,
    description: "Add one thing to an existing routine. Get the routine's id from a search \
                  or list first — you cannot invent it.",
    params: &[
        ActionParam::text(
            "group_id",
            "Identity of the routine to add to, from a search or list of routines.",
            64,
        ),
        ActionParam::text(
            "name",
            "The thing to be done, phrased as the user would.",
            200,
        ),
        ActionParam::text(
            "estimated_duration_min",
            "Roughly how many whole minutes it takes.",
            8,
        )
        .checked_by(valid_minutes),
        // Steps added together all took APPEND_ORDER and tied, so their order
        // was left to chance (dev, 2026-10-11).
        ActionParam::resolved(
            "order",
            "Filled in automatically when the user approves: after the routine's last \
             item. You cannot set it.",
            10,
        ),
    ],
    produces: &[EventType::RoutineItemAdded],
    reversible: true,
    reversibility: "An added item is undone by removing it, which is a soft delete.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

const ROUTINE_MODIFY_ITEM: ActionType = ActionType {
    name: "routine.modify_item",
    kind: ActionKind::RoutineModifyItem,
    feature: Feature::Routines,
    description: "Rename one item in a routine, change how long it is expected to take, or \
                  both. Give only what should change.",
    params: &[
        ActionParam::text(
            "item_id",
            "Identity of the item to change, from reading the routine it belongs to.",
            64,
        ),
        ActionParam::text(
            "name",
            "The item's new wording. Omit to leave it alone.",
            200,
        )
        .optional(),
        ActionParam::text(
            "estimated_duration_min",
            "The new estimate in whole minutes. Omit to leave it alone.",
            8,
        )
        .optional()
        .checked_by(valid_minutes),
    ],
    produces: &[EventType::RoutineItemModified],
    reversible: true,
    reversibility: "The log holds the prior wording and estimate, so a change can be reversed \
                    by applying the old values.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// A day in exactly the app's spelling, or the reason it is not one.
///
/// Round-tripped because `chrono` accepts `2026-8-14`, and the completion row id concatenates
/// the date, so an unpadded day keys a different row that the app's undo would leave behind.
fn canonical_date(value: &str) -> Result<chrono::NaiveDate, String> {
    let date = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map_err(|_| "must be a day written as YYYY-MM-DD".to_string())?;
    if date.format("%Y-%m-%d").to_string() != value {
        return Err("must be a day written as YYYY-MM-DD, with the zeroes".to_string());
    }
    Ok(date)
}

/// A day something is claimed to have happened on: canonical, and not ahead of
/// today.
///
/// Time-dependent but safe: proposals re-validate at approval, and time only moves a date the
/// permissive way, so waiting can never invalidate a live proposal.
fn valid_completion_date(value: &str) -> Result<(), String> {
    if canonical_date(value)? > super::memory::today() {
        return Err("cannot be a day that has not happened yet".to_string());
    }
    Ok(())
}

/// A day that is allowed to be in the future, for scheduling something.
fn valid_future_date(value: &str) -> Result<(), String> {
    canonical_date(value).map(|_| ())
}

/// One hledger transaction, checked by the parser that will build it.
///
/// Validation and construction must call the same function. A cheaper check
/// here — "does it start with a date" — would accept entries `build_events` then
/// refuses at approval, which is the worst moment to discover it: the user has
/// already agreed to something the app cannot carry out.
fn valid_ledger_entry(value: &str) -> Result<(), String> {
    crate::journal_import::parse_one_entry(value).map(|_| ())
}

/// A tag, by the domain's own `FromStr` — bare word or `key:value`.
fn valid_tag(value: &str) -> Result<(), String> {
    value.parse::<Tag>().map(|_| ())
}

/// How many routine items one proposal may name.
///
/// Sized by what a person can check, not by what a routine can hold. The
/// card states the batch as a count and the rationale names the items; past a
/// dozen or so the user is agreeing to a number rather than to a claim, and the
/// approval stops being one. A longer routine is not refused — it is two
/// proposals, which is also two chances to disagree.
const BATCH_LIMIT: usize = 12;

/// Marking routine items done on a given day.
///
/// A claim about the world, so the card carries what it read ("you wrote about it on the
/// 14th"). Grantable on purpose: reversible, and re-ticking what the journal says is the friction
/// readability was for. One card per reading, no partial approval; never split a batch at
/// approval, since the proposal the user read is what is approved.
const ROUTINE_COMPLETE: ActionType = ActionType {
    name: "routine.complete",
    kind: ActionKind::RoutineComplete,
    feature: Feature::Routines,
    description: "Mark routine items done on a particular day. Use this when what you have \
                  read says they did them — a journal entry describing the morning, for \
                  example. Name every item from the same routine and the same day in one \
                  call; use another call for another day or another routine. The day is the \
                  day they did it, not today. Do not mark something done because it was \
                  scheduled.",
    params: &[
        ActionParam::list(
            "item_ids",
            "Identities of the items they did, from reading the routine they belong to. A \
             list even when it names only one.",
            64,
            BATCH_LIMIT,
        ),
        ActionParam::text(
            "group_id",
            "Identity of the routine that item belongs to, from the same read.",
            64,
        ),
        ActionParam::text(
            "date",
            "The day it was done, as YYYY-MM-DD. Take it from what you read, not from \
             today's date.",
            10,
        )
        .checked_by(valid_completion_date),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::RoutineItemCompleted],
    // Rule 1: `routine_item_completion_undone` deletes the row outright, and the
    // completion event stays in the log. Rule 2: nothing leaves the log. Rule 3:
    // a tick is not shown to anyone at the moment it lands.
    reversible: true,
    reversibility: "A completion is undone by the undo event, which deletes the row; the log \
                    keeps both.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

const ROUTINE_SKIP: ActionType = ActionType {
    name: "routine.skip",
    kind: ActionKind::RoutineSkip,
    feature: Feature::Routines,
    description: "Mark routine items deliberately skipped on a particular day, with the \
                  reason if they gave one. A skip is a decision they made, not an item left \
                  undone — leave an unmentioned item alone. Name every item skipped for the \
                  same reason on the same day in one call.",
    params: &[
        ActionParam::list(
            "item_ids",
            "Identities of the items they skipped, from reading the routine they belong to. \
             A list even when it names only one.",
            64,
            BATCH_LIMIT,
        ),
        ActionParam::text(
            "group_id",
            "Identity of the routine that item belongs to, from the same read.",
            64,
        ),
        ActionParam::text("date", "The day it was skipped, as YYYY-MM-DD.", 10)
            .checked_by(valid_completion_date),
        ActionParam::text(
            "reason",
            "Why, in their words if they gave one — one reason covering everything in this \
             call. Omit rather than inventing one.",
            300,
        )
        .optional(),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::RoutineItemSkipped],
    reversible: true,
    reversibility: "A skip is undone by the skip-undo event, which deletes the row; the log \
                    keeps both.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// One ledger entry, written as the user's own journal would hold it.
///
/// hledger text, not two-account arguments, which would silently refuse a split receipt.
/// `journal_import::parse_one_entry` is the only parser: validation and `build_events` both call
/// it (`unsupported_syntax` lists the subtle cases).
const TRANSACTION_RECORD: ActionType = ActionType {
    name: "transaction.record",
    kind: ActionKind::TransactionRecord,
    feature: Feature::Finances,
    description: "Record a transaction in the ledger, written as an hledger entry: a date and \
                  description line, then one indented posting per account. Use this for money \
                  you have read about and cannot find in the ledger — a receipt, a confirmation \
                  email. Postings must balance to zero; you may leave the amount off exactly \
                  one of them and it will be worked out. Use only accounts this ledger already \
                  has: look at past transactions with the same payee and follow them. An \
                  account the ledger does not have is refused. Shape:\n\
                  YYYY-MM-DD Payee and what it was\n    \
                  <spending account>  4.20 CAD\n    \
                  <paying account>  -4.20 CAD",
    params: &[
        ActionParam::text(
            "entry",
            "The whole entry in hledger syntax, date line first, postings indented beneath. \
             One transaction only.",
            4_000,
        )
        .verbatim()
        .checked_by(valid_ledger_entry),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::TransactionRecorded],
    // Rule 1: the log holds the record, and a deletion event undoes it. Rule 2:
    // nothing leaves the log. Rule 3: a transaction is not shown to anyone at the
    // moment it lands.
    reversible: true,
    reversibility: "Recording is undone by deleting the transaction; both stay in the log.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// The batch that earns its keep. Categorising is the ledger's drudge work and
/// is nearly always "these twelve are all Groceries" — one claim over many rows,
/// which is exactly the shape [`ActionParam::list`] documents.
const TRANSACTION_CATEGORIZE: ActionType = ActionType {
    name: "transaction.categorize",
    kind: ActionKind::TransactionCategorize,
    feature: Feature::Finances,
    description: "Put transactions into a category. Name every transaction taking the same \
                  category in one call; use another call for another category. Most \
                  transactions start with no category at all, so this is usually filling a \
                  blank rather than correcting one.",
    params: &[
        ActionParam::list(
            "txn_ids",
            "Identities of the transactions, from searching or listing them. A list even when \
             it names only one.",
            64,
            BATCH_LIMIT,
        ),
        ActionParam::text(
            "category",
            "The category they all belong in, as the user already spells it elsewhere.",
            120,
        ),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::TransactionCategorized],
    // Rule 1: the prior category is whatever the previous categorization event
    // said, and its absence means there was none — either way the log decides it.
    // Rule 2: nothing leaves the log. Rule 3: a category is not shown to anyone at
    // the moment it lands.
    reversible: true,
    reversibility: "The previous category is the previous event, and no such event means it \
                    had none; either way the log restores it.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// One transaction, unlike its neighbour, because tagging *replaces*.
/// `TransactionTaggedPayload` overwrites the whole set, so a batch would apply one
/// list of tags to rows whose existing tags differ — approving a single card would
/// silently erase distinctions the user made by hand. The batch shape is right for
/// categorising and wrong here, and the difference is in the payload, not in taste.
const TRANSACTION_TAG: ActionType = ActionType {
    name: "transaction.tag",
    kind: ActionKind::TransactionTag,
    feature: Feature::Finances,
    description: "Replace the tags on one transaction. Send the complete set you want it to \
                  end up with, including any it already has that should stay — tags not listed \
                  are removed. A tag is either a bare word or `key:value`.",
    params: &[
        ActionParam::text(
            "txn_id",
            "Identity of the transaction, from searching or listing.",
            64,
        ),
        ActionParam::list(
            "tags",
            "The complete tag set it should end up with. `key:value` or a bare word.",
            120,
            BATCH_LIMIT,
        )
        .checked_by(valid_tag),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::TransactionTagged],
    reversible: true,
    reversibility: "The previous tag set is the previous event, and no such event means it had \
                    none; either way the log restores it.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Description and date only, never the postings: ruling 8 (RULINGS.md).
///
/// The projection would apply a `postings` rewrite, letting a model restate an amount as a
/// wording fix. A proposed amount needs its own action whose card shows both numbers.
const TRANSACTION_UPDATE: ActionType = ActionType {
    name: "transaction.update",
    kind: ActionKind::TransactionUpdate,
    feature: Feature::Finances,
    description: "Correct the description or the date of a transaction that already exists. \
                  Send only what changes. You cannot change amounts or accounts this way — if \
                  those are wrong, say so rather than proposing a correction.",
    params: &[
        ActionParam::text(
            "txn_id",
            "Identity of the transaction, from searching or listing.",
            64,
        ),
        ActionParam::text("description", "The corrected description.", 500).optional(),
        ActionParam::text("date", "The corrected date, as YYYY-MM-DD.", 10)
            .optional()
            .checked_by(valid_future_date),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::TransactionUpdated],
    reversible: true,
    reversibility: "The prior description and date are in the events before this one.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Marking a transaction reconciled against a named statement.
///
/// The one action asserting that something was checked. Proposable under ruling 8 (RULINGS.md)
/// because `statement_source` is required: the user confirms a cited statement, not a feeling.
/// Irreversible (there is no un-clear), so never grantable: ruling 3 (RULINGS.md).
const TRANSACTION_CLEAR: ActionType = ActionType {
    name: "transaction.clear",
    kind: ActionKind::TransactionClear,
    feature: Feature::Finances,
    description: "Mark a transaction reconciled against a statement you have actually read. \
                  Name the statement it appears on — you cannot propose this from a belief \
                  that the payment probably went through, only from having seen it on one.",
    params: &[
        ActionParam::text(
            "txn_id",
            "Identity of the transaction, from searching or listing.",
            64,
        ),
        ActionParam::text(
            "statement_source",
            "The statement it appears on, named as the archive names it.",
            200,
        ),
        ActionParam::text(
            "cleared_date",
            "The date it cleared according to that statement, as YYYY-MM-DD.",
            10,
        )
        .checked_by(valid_completion_date),
        ActionParam::evidence(
            "evidence",
            "Filled in automatically from the records you opened. You cannot set it.",
        ),
    ],
    produces: &[EventType::TransactionCleared],
    // Rule 1 fails: no event un-clears a transaction, so the log cannot restore
    // the prior state. Recorded rather than worked around — an action that cannot
    // be undone is exactly what the flag is for.
    reversible: false,
    reversibility: "Nothing un-clears a transaction; there is no inverse event to append.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// A field `task.update` may clear, spelled as `TaskField` serializes it.
fn valid_task_field(value: &str) -> Result<(), String> {
    serde_json::from_value::<crate::tasks::TaskField>(json!(value))
        .map(|_| ())
        .map_err(|_| "must be one of project, estimate, due, scheduled, note, repeat".to_string())
}

/// Ruling 100 (RULINGS.md): tasks are made in chat; due is a real deadline only (130).
const TASK_CREATE: ActionType = ActionType {
    name: "task.create",
    kind: ActionKind::TaskCreate,
    feature: Feature::Tasks,
    description: "Add something the user means to do. Give a due date only for a real \
                  external deadline (a course, a bill, one the user stated); the day they \
                  intend to do it is `scheduled`. A repeating obligation such as rent takes \
                  a repeat rule, and each occurrence becomes its own task.",
    params: &[
        ActionParam::text("title", "One line saying what is to be done.", 200),
        ActionParam::text(
            "project_id",
            "Identity of the project it belongs to, from a search of projects.",
            64,
        )
        .optional(),
        ActionParam::text(
            "due",
            "The deadline, as YYYY-MM-DD or YYYY-MM-DD HH:MM in the user's time.",
            16,
        )
        .optional()
        .checked_by(crate::tasks::valid_due),
        ActionParam::text(
            "scheduled",
            "The day they intend to do it, as YYYY-MM-DD.",
            10,
        )
        .optional()
        .checked_by(valid_future_date),
        ActionParam::text(
            "estimate_min",
            "The user's own estimate in whole minutes, if they gave one.",
            8,
        )
        .optional()
        .checked_by(valid_minutes),
        ActionParam::text(
            "repeat",
            "For a repeating obligation: every:Nd, weekly:<day>, monthly:<1-31>, \
             monthly:last or yearly:MM-DD.",
            16,
        )
        .optional()
        .checked_by(crate::tasks::valid_repeat),
        ActionParam::text("note", "Anything the title cannot carry.", 400).optional(),
        ActionParam::text(
            "hub_id",
            "When taking over a hub_task, its identity, so the project stops listing it.",
            64,
        )
        .optional(),
        ActionParam::text(
            "deadline_uid",
            "When the task is for a deadline record, that deadline's identity; its due date \
             then follows the feed.",
            200,
        )
        .optional(),
    ],
    produces: &[EventType::TaskCreated],
    reversible: true,
    reversibility: "A task is undone by dropping it; the log keeps it.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

const TASK_UPDATE: ActionType = ActionType {
    name: "task.update",
    kind: ActionKind::TaskUpdate,
    feature: Feature::Tasks,
    description: "Change a task: give only what should change, and list in `clear` any field \
                  that should become empty. Moving a task to another day is a new \
                  `scheduled` date.",
    params: &[
        ActionParam::text("task_id", "Identity of the task, from searching tasks.", 64),
        ActionParam::text("title", "A new title.", 200).optional(),
        ActionParam::text("project_id", "Identity of the project to move it to.", 64).optional(),
        ActionParam::text("due", "A new deadline, YYYY-MM-DD or YYYY-MM-DD HH:MM.", 16)
            .optional()
            .checked_by(crate::tasks::valid_due),
        ActionParam::text("scheduled", "A new intended day, YYYY-MM-DD.", 10)
            .optional()
            .checked_by(valid_future_date),
        ActionParam::text("estimate_min", "A new estimate in whole minutes.", 8)
            .optional()
            .checked_by(valid_minutes),
        ActionParam::text("repeat", "A new repeat rule.", 16)
            .optional()
            .checked_by(crate::tasks::valid_repeat),
        ActionParam::text("note", "A new note.", 400).optional(),
        ActionParam::list(
            "clear",
            "Fields to empty: project, estimate, due, scheduled, note, repeat.",
            16,
            6,
        )
        .optional()
        .checked_by(valid_task_field),
    ],
    produces: &[EventType::TaskModified],
    reversible: true,
    reversibility: "A change is undone by another change back; the log keeps the old values.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Ruling 93 (RULINGS.md): the actual is asked at completion when no timer ran.
const TASK_COMPLETE: ActionType = ActionType {
    name: "task.complete",
    kind: ActionKind::TaskComplete,
    feature: Feature::Tasks,
    description: "Mark a task done. If no timer ran for it, ask the user how long it took and \
                  pass that as `actual_min`; never guess it.",
    params: &[
        ActionParam::text("task_id", "Identity of the task, from searching tasks.", 64),
        ActionParam::text(
            "actual_min",
            "How long it took, in whole minutes, as they said.",
            8,
        )
        .optional()
        .checked_by(valid_minutes),
    ],
    produces: &[EventType::TaskStatusSet],
    reversible: true,
    reversibility: "Done is undone by setting the task back to todo.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

const TASK_DROP: ActionType = ActionType {
    name: "task.drop",
    kind: ActionKind::TaskDrop,
    feature: Feature::Tasks,
    description: "Drop a task the user no longer means to do. It stays in the record.",
    params: &[ActionParam::text(
        "task_id",
        "Identity of the task, from searching tasks.",
        64,
    )],
    produces: &[EventType::TaskStatusSet],
    reversible: true,
    reversibility: "Dropped is undone by setting the task back to todo.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Ruling 123 (RULINGS.md): a course is a project with its code and term.
const PROJECT_CREATE: ActionType = ActionType {
    name: "project.create",
    kind: ActionKind::ProjectCreate,
    feature: Feature::Tasks,
    description: "Start a project: tasks with one outcome. For a course, give its code and \
                  term, and the term's last day as `ends_on`.",
    params: &[
        ActionParam::text("name", "What the user calls it.", 120),
        ActionParam::text("course", "A course code, e.g. ME 641.", 32).optional(),
        ActionParam::text("term", "The term, e.g. Fall 2026.", 32).optional(),
        ActionParam::text("ends_on", "When it should close, as YYYY-MM-DD.", 10)
            .optional()
            .checked_by(valid_future_date),
    ],
    produces: &[EventType::TaskProjectCreated],
    reversible: true,
    reversibility: "A project is undone by closing it; the log keeps it.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

const PROJECT_CLOSE: ActionType = ActionType {
    name: "project.close",
    kind: ActionKind::ProjectClose,
    feature: Feature::Tasks,
    description: "Close a finished project. Ask about any task in it still open first.",
    params: &[ActionParam::text(
        "project_id",
        "Identity of the project, from searching projects.",
        64,
    )],
    produces: &[EventType::TaskProjectClosed],
    reversible: false,
    reversibility: "No event reopens a project, so the log cannot restore it.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Ruling 100 (RULINGS.md): the day's plan is one batch proposal; a re-plan supersedes it (117).
const PLAN_SET: ActionType = ActionType {
    name: crate::planning::plan::PLAN_SET,
    kind: ActionKind::PlanSet,
    feature: Feature::Planning,
    description: "Propose the plan for one day: timed blocks for deep work and an untimed list \
                  for small things. Blocks must sit in the day's free time; a block on a \
                  calendar event, on travel, outside the window or on another block is refused \
                  with the reason. To change an existing plan, propose the whole day again.",
    params: &[
        ActionParam::text("date", "The day planned, as YYYY-MM-DD.", 10)
            .checked_by(valid_future_date),
        ActionParam::list(
            "blocks",
            "Timed blocks in the user's local time, each written HH:MM-HH:MM then a title, \
             like \"14:00-15:30 Essay draft\".",
            120,
            crate::planning::plan::MAX_BLOCKS,
        )
        .optional()
        .checked_by(crate::planning::plan::valid_block),
        ActionParam::list(
            "untimed",
            "Small things for the day with no set time, each ending in its estimate, like \
             \"Email the TA (10 min)\".",
            160,
            crate::planning::plan::MAX_UNTIMED,
        )
        .optional()
        .checked_by(crate::planning::plan::valid_untimed),
        ActionParam::resolved(
            "resolved",
            "The blocks as instants, worked out at approval.",
            8_000,
        ),
    ],
    produces: &[EventType::DayPlanAccepted],
    reversible: true,
    reversibility: "The calendar is never written, so a plan is undone by planning the day \
                    again; the log keeps both.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Ruling 134 (RULINGS.md): the monthly review sets a few goals in his words; a later set for the
/// month replaces the earlier one.
const GOAL_SET: ActionType = ActionType {
    name: crate::planning::goals::GOAL_SET,
    kind: ActionKind::GoalSet,
    feature: Feature::Planning,
    description: "Propose the goals for one month: a few short lines in the user's own words. \
                  They replace any goals already set for that month, so propose the whole set.",
    params: &[
        ActionParam::text("month", "The month, as YYYY-MM.", 7)
            .checked_by(crate::planning::goals::valid_month),
        ActionParam::list(
            "goals",
            "The goals, one short line each, like \"Thesis ch. 2 drafted by 1 Dec\".",
            crate::planning::goals::MAX_GOAL_CHARS,
            crate::planning::goals::MAX_GOALS,
        )
        .checked_by(crate::planning::goals::valid_goal),
    ],
    produces: &[EventType::MonthGoalsSet],
    reversible: true,
    reversibility: "Setting the month's goals again replaces them; the log keeps both.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Why the day's blocks ran long or short, answered in the evening shutdown: one card a night.
const BLOCK_WHY: ActionType = ActionType {
    name: crate::planning::misses::BLOCK_WHY,
    kind: ActionKind::BlockWhy,
    feature: Feature::Planning,
    description: "Record why the day's blocks ran long or short, as the user said, all in one.",
    params: &[
        ActionParam::text("date", "The day the blocks were on, as YYYY-MM-DD.", 10)
            .checked_by(valid_future_date),
        ActionParam::list(
            "answers",
            "One per block: \"HH:MM reason\" or \"HH:MM reason: note\", the reason one of \
             energy, distraction, interruptions, method, estimate, other.",
            crate::planning::misses::MAX_ANSWER_CHARS,
            crate::planning::misses::MAX_ASKED,
        )
        .checked_by(crate::planning::misses::valid_answer),
    ],
    produces: &[EventType::BlockReasonsGiven],
    reversible: true,
    reversibility: "A later answer for the same block replaces it; the log keeps both.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// His answer to a calendar question: whether an all-day series takes the day (ruling 111),
/// where a series is held (126), or which of two clashing events he goes to (116).
const CALENDAR_ANSWER: ActionType = ActionType {
    name: crate::calendar::sync::CALENDAR_ANSWER,
    kind: ActionKind::CalendarAnswer,
    feature: Feature::Planning,
    description: "Record the user's answer to one open calendar question, as they gave it.",
    params: &[
        ActionParam::text("kind", "Which question.", 10).one_of(&["takes_day", "place", "clash"]),
        ActionParam::text(
            "series",
            "For takes_day and place: the series as listed.",
            300,
        )
        .optional(),
        ActionParam::text("takes_day", "For takes_day: yes or no.", 3)
            .optional()
            .one_of(&["yes", "no"]),
        ActionParam::text("place", "For place: the place's name.", 80).optional(),
        ActionParam::text("day", "For clash: the day, as YYYY-MM-DD.", 10).optional(),
        ActionParam::text("a", "For clash: the first id listed.", 300).optional(),
        ActionParam::text("b", "For clash: the second id listed.", 300).optional(),
        ActionParam::text("going_to", "For clash: the id of the one they go to.", 300).optional(),
    ],
    produces: &[EventType::CalendarAnswered],
    reversible: true,
    reversibility: "A later answer to the same question replaces it; the log keeps both.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Rulings 102 and 128 (RULINGS.md): a fact about a person, confirmed by him, citing the line it
/// rests on. Proposed only from the `person` verb, which a zero-retention seat alone holds (107).
const PERSON_FACT: ActionType = ActionType {
    name: crate::people::assistant::PERSON_FACT,
    kind: ActionKind::PersonFact,
    feature: Feature::People,
    description: "Record one fact about a person that the user's records state: who they are, \
                  what they do, a life event, an identifying detail, or where they can be found.",
    params: &[
        ActionParam::text("person_id", "The person's id, from the `person` verb.", 64),
        ActionParam::text("kind", "The kind of fact.", 20)
            .one_of(crate::people::assistant::FACT_KINDS),
        ActionParam::text(
            "line",
            "One short line in the user's words, like \"Postdoc in my lab\".",
            160,
        ),
        ActionParam::text("as_of", "The date it was true as of, YYYY-MM-DD.", 10)
            .checked_by(crate::people::assistant::valid_date),
        ActionParam::text("quote", "The exact words of the record it rests on.", 300).optional(),
        ActionParam::text(
            "source",
            "That record: `journal:YYYY-MM-DD`, `task:<id>` or `email:<document id>`.",
            80,
        )
        .optional()
        .checked_by(crate::people::assistant::valid_source),
    ],
    produces: &[EventType::FactRecorded],
    reversible: true,
    reversibility: "A fact is retracted from the person's page; the log keeps it.",
    autonomy: Autonomy::AlwaysAsk,
    trigger: Trigger::OnRequest,
};

/// Every action this build knows, enabled or not.
pub const ALL_ACTIONS: &[ActionType] = &[
    NOTE_CREATE,
    NOTE_APPEND,
    NOTE_REVISE,
    NOTE_RENAME,
    BELIEF_RECORD,
    BELIEF_SUPERSEDE,
    ROUTINE_CREATE,
    ROUTINE_ADD_ITEM,
    ROUTINE_MODIFY_ITEM,
    ROUTINE_COMPLETE,
    ROUTINE_SKIP,
    TRANSACTION_RECORD,
    TRANSACTION_CATEGORIZE,
    TRANSACTION_TAG,
    TRANSACTION_UPDATE,
    TRANSACTION_CLEAR,
    TASK_CREATE,
    TASK_UPDATE,
    TASK_COMPLETE,
    TASK_DROP,
    PROJECT_CREATE,
    PROJECT_CLOSE,
    PLAN_SET,
    GOAL_SET,
    BLOCK_WHY,
    CALENDAR_ANSWER,
    PERSON_FACT,
];

/// The actions whose feature is on, which is the set the model is told about.
pub fn available(config: &ResolvedConfig) -> Vec<&'static ActionType> {
    ALL_ACTIONS
        .iter()
        .filter(|a| config.enabled(a.feature))
        .collect()
}

/// Look one up by name, honouring the feature switch.
///
/// A disabled action is `None` rather than a distinct error: to a caller it does
/// not exist, and saying "exists but is off" would leak the shape of a feature
/// the user turned off into the model's view of the app.
pub fn lookup(config: &ResolvedConfig, name: &str) -> Option<&'static ActionType> {
    ALL_ACTIONS
        .iter()
        .find(|a| a.name == name && config.enabled(a.feature))
}

/// The actions that operate on one record type, for `describe_type`.
///
/// Matched on the `{type}.` prefix of the action name. That is a convention this
/// module owns on both sides — the names are written here — so it is a cheap
/// mapping rather than a guess about someone else's data.
pub fn for_type(config: &ResolvedConfig, type_name: &str) -> Vec<&'static ActionType> {
    let prefix = format!("{type_name}.");
    available(config)
        .into_iter()
        .filter(|a| a.name.starts_with(&prefix))
        .collect()
}

/// What went wrong with a proposal's arguments.
///
/// A string rather than a typed error set, because every consumer renders it: the
/// model sees it as the verb's result and recovers on the next turn, and the
/// approving client shows it when a stored proposal no longer validates.
pub type ArgError = String;

/// Check a proposal's arguments against its declaration, returning the normalized
/// object to store.
///
/// Unknown keys are rejected, never dropped: today's meaningless key means something after the
/// next action, and a dropped one stores a proposal unlike what was proposed.
pub fn validate_args(action: &ActionType, args: &Value) -> Result<Value, ArgError> {
    let Some(obj) = args.as_object() else {
        return Err(format!("`args` for {} must be an object", action.name));
    };

    for key in obj.keys() {
        if !action.params.iter().any(|p| p.key == key) {
            let known: Vec<&str> = action
                .params
                .iter()
                .filter(|p| p.is_model_supplied())
                .map(|p| p.key)
                .collect();
            return Err(format!(
                "{} has no argument `{key}`; it takes {}",
                action.name,
                known.join(", ")
            ));
        }
    }

    let mut out = serde_json::Map::new();
    for param in action.params {
        // Evidence is filled from the trace after the run, so it is absent when
        // the model's call is checked and present when the stored proposal is
        // re-checked at approval. Both are valid; what is never valid is the
        // model having written it.
        if param.source == ParamSource::EvidenceFromTrace {
            if let Some(value) = obj.get(param.key) {
                let Some(items) = value.as_array() else {
                    return Err(format!("{}'s `{}` must be a list", action.name, param.key));
                };
                for item in items {
                    let has_identity = item.get("kind").and_then(|v| v.as_str()).is_some()
                        && item.get("id").and_then(|v| v.as_str()).is_some();
                    if !has_identity {
                        return Err(format!(
                            "{}'s `{}` entries each need a `kind` and an `id`",
                            action.name, param.key
                        ));
                    }
                }
                out.insert(param.key.to_string(), value.clone());
            }
            continue;
        }

        // Its own branch so an empty value survives: deleting a note's last line resolves to an
        // empty body, which must stay distinguishable from a resolution that never ran.
        if param.source == ParamSource::ResolvedAtApproval {
            if let Some(value) = obj.get(param.key) {
                let Some(text) = value.as_str() else {
                    return Err(format!("{}'s `{}` must be text", action.name, param.key));
                };
                if text.chars().count() > param.max_chars {
                    return Err(format!(
                        "{}'s `{}` is longer than {} characters",
                        action.name, param.key, param.max_chars
                    ));
                }
                out.insert(param.key.to_string(), json!(text));
            }
            continue;
        }

        match obj.get(param.key) {
            None => {
                if param.required {
                    return Err(format!("{} needs `{}`", action.name, param.key));
                }
            }
            Some(value) => match param.shape {
                ParamShape::Text => match checked_text(action, param, param.key, value)? {
                    Some(checked) => {
                        out.insert(param.key.to_string(), checked);
                    }
                    None if param.required => {
                        return Err(format!("{}'s `{}` is empty", action.name, param.key));
                    }
                    // Blank and optional: dropped rather than stored, so an
                    // argument the model declined to fill is absent from the
                    // payload instead of present and meaningless.
                    None => {}
                },
                ParamShape::TextList { max_items } => {
                    let Some(items) = value.as_array() else {
                        return Err(format!(
                            "{}'s `{}` must be a list, even when it names only one",
                            action.name, param.key
                        ));
                    };
                    // An empty optional list is dropped, as a blank optional text is: refusing
                    // it taught the model to pad `plan.set`'s untimed list with a placeholder.
                    if items.is_empty() {
                        if param.required {
                            return Err(format!("{}'s `{}` is empty", action.name, param.key));
                        }
                        continue;
                    }
                    if items.len() > max_items {
                        return Err(format!(
                            "{}'s `{}` takes at most {max_items} at a time; propose the rest \
                             separately",
                            action.name, param.key
                        ));
                    }
                    let mut checked = Vec::with_capacity(items.len());
                    for (index, item) in items.iter().enumerate() {
                        let label = format!("{}[{index}]", param.key);
                        match checked_text(action, param, &label, item)? {
                            // Refused rather than quietly deduplicated. The same
                            // identity twice means the model has lost track of
                            // what it is acting on, and downstream the UPSERT
                            // would make the second write a silent no-op — the
                            // confusion would land in the log and nowhere else.
                            Some(value) if checked.contains(&value) => {
                                return Err(format!(
                                    "{}'s `{}` names the same one twice",
                                    action.name, param.key
                                ));
                            }
                            Some(value) => checked.push(value),
                            None => {
                                return Err(format!("{}'s `{label}` is empty", action.name));
                            }
                        }
                    }
                    out.insert(param.key.to_string(), Value::Array(checked));
                }
                // Unreachable by construction — only `ActionParam::evidence`
                // builds this shape and it sets the source the branch above
                // catches — but said as a message rather than a panic, because
                // this function's whole job is to be the thing model output
                // cannot crash.
                ParamShape::Records => {
                    return Err(format!(
                        "{}'s `{}` is filled in by the system",
                        action.name, param.key
                    ));
                }
            },
        }
    }

    Ok(Value::Object(out))
}

/// One text value held to a parameter's rules, or the reason it is not one.
///
/// One definition for [`ParamShape::Text`] and each [`ParamShape::TextList`] element; `label`
/// names `key[3]` so the model knows which. `Ok(None)` is blank: dropped when lone and optional,
/// refused in a list, where it would shorten the batch.
fn checked_text(
    action: &ActionType,
    param: &ActionParam,
    label: &str,
    value: &Value,
) -> Result<Option<Value>, ArgError> {
    let Some(text) = value.as_str() else {
        return Err(format!("{}'s `{label}` must be text", action.name));
    };
    // Trimmed unless the parameter asked not to be. See
    // [`ActionParam::verbatim`] for why an anchored splice is the exception: a
    // trimmed replacement can come back byte-identical to what it replaces.
    // Blankness is still judged on the trimmed form either way, so a verbatim
    // argument holding only spaces is blank rather than a value made of nothing.
    let text = if param.verbatim { text } else { text.trim() };
    if text.trim().is_empty() {
        return Ok(None);
    }
    if text.chars().count() > param.max_chars {
        return Err(format!(
            "{}'s `{label}` is longer than {} characters",
            action.name, param.max_chars
        ));
    }
    // Compared case-insensitively and stored lowercased: a model writing "High"
    // means the same thing, and refusing it would spend a turn on nothing.
    if let Some(allowed) = param.allowed {
        let lowered = text.to_lowercase();
        if !allowed.contains(&lowered.as_str()) {
            return Err(format!(
                "{}'s `{label}` must be one of {}",
                action.name,
                allowed.join(", ")
            ));
        }
        return Ok(Some(json!(lowered)));
    }
    // The domain's own error text is passed through rather than rewritten: it
    // already names the bounds, and the model reads this on the turn it called,
    // while it can still fix the value.
    if let Some(check) = param.validator
        && let Err(why) = check(text)
    {
        return Err(format!("{}'s `{label}`: {why}", action.name));
    }
    Ok(Some(json!(text)))
}

/// Whether an action takes system-filled evidence, and under which key.
pub fn evidence_key(action: &ActionType) -> Option<&'static str> {
    action
        .params
        .iter()
        .find(|p| p.source == ParamSource::EvidenceFromTrace)
        .map(|p| p.key)
}

/// Turn approved arguments into the events that carry them out.
///
/// The only per-kind branching: a new action is one arm here and one entry above. Identity is
/// minted at approval, so approving twice is the caller's status check, not a silent duplicate.
pub fn build_events(
    action: &ActionType,
    args: &Value,
    device_id: &str,
) -> Result<Vec<NewEvent>, ArgError> {
    // Re-validate rather than trusting the stored object. A proposal can be
    // approved long after it was made, by a build whose declaration has moved.
    let args = validate_args(action, args)?;

    match action.kind {
        ActionKind::NoteCreate => {
            let title = args["title"].as_str().unwrap_or_default();
            let body = args["body"].as_str().unwrap_or_default();
            let note_id = ulid::Ulid::new().to_string();
            Ok(vec![NewEvent::generic_note_created(
                device_id, &note_id, title, body, None,
            )])
        }
        // Both key on the note they change, not on a fresh identity — the
        // aggregate is the note, and `NotesProjection` addresses the row by
        // `aggregate_id`. A minted id here would write to a note nobody has.
        ActionKind::NoteAppend => {
            let note_id = args["note_id"].as_str().unwrap_or_default().to_string();
            Ok(vec![note_event(
                EventType::GenericNoteAppended,
                note_id.clone(),
                device_id,
                json!({
                    "note_id": note_id,
                    "added_text": args["added_text"].as_str().unwrap_or_default(),
                }),
            )])
        }
        // Reads the body it writes, never builds one. The splice lives in
        // `revise::splice` and runs in `inbox::resolve_args`, which is the only
        // place that can see the note as it stands at approval. An absent
        // `raw_text` means that step did not run, and the only safe answer is to
        // refuse: the alternatives are writing an empty body over the note, or
        // writing the anchor as if it were the body.
        ActionKind::NoteRevise => {
            let note_id = args["note_id"].as_str().unwrap_or_default().to_string();
            let Some(raw_text) = args.get("raw_text").and_then(|v| v.as_str()) else {
                return Err(format!(
                    "{} cannot be built until its `raw_text` is resolved against the note",
                    action.name
                ));
            };
            Ok(vec![note_event(
                EventType::GenericNoteUpdated,
                note_id.clone(),
                device_id,
                json!({ "note_id": note_id, "raw_text": raw_text }),
            )])
        }
        ActionKind::NoteRename => {
            let note_id = args["note_id"].as_str().unwrap_or_default().to_string();
            Ok(vec![note_event(
                EventType::GenericNoteRenamed,
                note_id.clone(),
                device_id,
                json!({
                    "note_id": note_id,
                    "title": args["title"].as_str().unwrap_or_default(),
                }),
            )])
        }
        ActionKind::BeliefRecord => {
            let evidence: Vec<crate::events::RecordRef> = args
                .get("evidence")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let payload = crate::events::BeliefRecordedPayload {
                belief_id: ulid::Ulid::new().to_string(),
                statement: args["statement"].as_str().unwrap_or_default().to_string(),
                confidence: args["confidence"].as_str().unwrap_or("low").to_string(),
                review_after: args
                    .get("review_after")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                evidence,
            };
            NewEvent::belief_recorded(device_id, &payload)
                .map(|e| vec![e])
                .map_err(|e| e.to_string())
        }
        ActionKind::BeliefSupersede => {
            let payload = crate::events::BeliefSupersededPayload {
                belief_id: args["belief_id"].as_str().unwrap_or_default().to_string(),
                reason: args["reason"].as_str().map(str::to_string),
                superseded_by: None,
            };
            NewEvent::belief_superseded(device_id, &payload)
                .map(|e| vec![e])
                .map_err(|e| e.to_string())
        }
        ActionKind::RoutineCreate => {
            let group_id = ulid::Ulid::new().to_string();
            let mut events = vec![routine_event(
                EventType::RoutineGroupCreated,
                group_id.clone(),
                device_id,
                json!({
                    "name": args["name"].as_str().unwrap_or_default(),
                    "frequency": args["frequency"].as_str().unwrap_or("daily"),
                    "order": APPEND_ORDER,
                }),
            )];
            // Steps take their position from the list: the group is new, so
            // there is no last step to append after.
            let steps = args["steps"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            for (i, step) in steps.iter().filter_map(Value::as_str).enumerate() {
                let (name, mins) = parse_step(step)?;
                events.push(routine_event(
                    EventType::RoutineItemAdded,
                    ulid::Ulid::new().to_string(),
                    device_id,
                    json!({
                        "group_id": group_id,
                        "name": name,
                        "estimated_duration_min": mins,
                        "order": i as u32,
                    }),
                ));
            }
            Ok(events)
        }
        ActionKind::RoutineAddItem => {
            let item_id = ulid::Ulid::new().to_string();
            Ok(vec![routine_event(
                EventType::RoutineItemAdded,
                item_id,
                device_id,
                json!({
                    "group_id": args["group_id"].as_str().unwrap_or_default(),
                    "name": args["name"].as_str().unwrap_or_default(),
                    "estimated_duration_min": minutes(&args, "estimated_duration_min").unwrap_or(0),
                    "order": args
                        .get("order")
                        .and_then(|v| v.as_str())
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(APPEND_ORDER),
                }),
            )])
        }
        ActionKind::RoutineModifyItem => {
            // The `changes` object is built here, key by key, rather than
            // taken from the model. `RoutineItemModifiedPayload.changes` is
            // free-form JSON, so passing a model-authored blob through would
            // hand it a write surface wider than the action declares — the one
            // place in this module where the payload's own flexibility is the
            // hazard.
            let mut changes = serde_json::Map::new();
            if let Some(name) = args["name"].as_str() {
                changes.insert("name".into(), json!(name));
            }
            if let Some(minutes) = minutes(&args, "estimated_duration_min") {
                changes.insert("estimated_duration_min".into(), json!(minutes));
            }
            if changes.is_empty() {
                return Err(format!(
                    "{} needs `name`, `estimated_duration_min`, or both",
                    action.name
                ));
            }
            let item_id = args["item_id"].as_str().unwrap_or_default().to_string();
            Ok(vec![routine_event(
                EventType::RoutineItemModified,
                item_id.clone(),
                device_id,
                json!({ "item_id": item_id, "changes": Value::Object(changes) }),
            )])
        }
        // The batch stops here. One proposal fans out into one event per item,
        // each carrying the singular `item_id` the app's own tick writes — so the
        // projection, the sync payload and the undo path never learn that
        // batching exists. Do not add a plural payload key to "match" the
        // argument: a second event shape for the same fact is a second thing the
        // projection has to fold, and the app would still only write the first.
        ActionKind::RoutineComplete => {
            // Recorded once, outside the loop, so every tick in one approval
            // shares a timestamp. Per-item clock reads would order the batch by
            // nothing more than iteration, and this column is a tiebreak
            // (`db::queries`) — a false ordering is worse than none.
            let recorded_at = chrono::Utc::now().to_rfc3339();
            Ok(item_ids(action, &args)?
                .into_iter()
                .map(|item_id| {
                    routine_event(
                        EventType::RoutineItemCompleted,
                        item_id.to_string(),
                        device_id,
                        json!({
                            "item_id": item_id,
                            "group_id": args["group_id"].as_str().unwrap_or_default(),
                            "date": args["date"].as_str().unwrap_or_default(),
                            // When it was *recorded*, not when the activity
                            // happened — `date` carries that, and a retroactive
                            // tick must not invent a clock time it never read.
                            // Safe because the column is only ever an ordering
                            // tiebreak, never rendered.
                            "completed_at": recorded_at,
                        }),
                    )
                })
                .collect())
        }
        ActionKind::RoutineSkip => Ok(item_ids(action, &args)?
            .into_iter()
            .map(|item_id| {
                let mut payload = json!({
                    "item_id": item_id,
                    "group_id": args["group_id"].as_str().unwrap_or_default(),
                    "date": args["date"].as_str().unwrap_or_default(),
                });
                // Absent rather than null: the payload skips serializing `None`,
                // so a reason-less skip written here has to match one written by
                // the app. One reason covers the batch — see the entry.
                if let Some(reason) = args["reason"].as_str() {
                    payload["reason"] = json!(reason);
                }
                routine_event(
                    EventType::RoutineItemSkipped,
                    item_id.to_string(),
                    device_id,
                    payload,
                )
            })
            .collect()),
        // Parsed again rather than carried over from `validate_args`. The
        // validator answers "could this be built"; this builds it, and the entry's
        // note explains why both go through the same function. A parse cached at
        // validation time would also be a parse from *whenever the proposal was
        // made*, which is the staleness `build_events` re-validates to avoid.
        ActionKind::TransactionRecord => {
            let raw = args["entry"].as_str().unwrap_or_default();
            let entry = crate::journal_import::parse_one_entry(raw)?;
            let txn_id = ulid::Ulid::new().to_string();
            let payload = TransactionRecordedPayload::new(
                txn_id.clone(),
                entry.date,
                entry.description,
                entry.postings,
            )
            .with_tags(entry.top_tags);
            Ok(vec![finance_event(
                EventType::TransactionRecorded,
                txn_id,
                device_id,
                serde_json::to_value(payload).map_err(|e| e.to_string())?,
            )])
        }
        // One event per transaction, one category across the batch — the same
        // shape as `routine.complete`, and for the same reason: what varies is the
        // identity, and everything else is the single claim the card states.
        ActionKind::TransactionCategorize => {
            let category = args["category"].as_str().unwrap_or_default().to_string();
            Ok(txn_ids(action, &args)?
                .into_iter()
                .map(|txn_id| {
                    finance_event(
                        EventType::TransactionCategorized,
                        txn_id.to_string(),
                        device_id,
                        json!({ "txn_id": txn_id, "category": category }),
                    )
                })
                .collect())
        }
        ActionKind::TransactionTag => {
            let txn_id = args["txn_id"].as_str().unwrap_or_default().to_string();
            // Kept as strings: `TransactionTaggedPayload` serializes each `Tag`
            // through `Display`, so `key:value` round-trips as written and there is
            // nothing to gain by parsing and re-rendering it here. `valid_tag`
            // already refused anything that would not parse.
            let tags: Vec<&str> = args["tags"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            Ok(vec![finance_event(
                EventType::TransactionTagged,
                txn_id.clone(),
                device_id,
                json!({ "txn_id": txn_id, "tags": tags }),
            )])
        }
        // `changes` is assembled key by key from the declared arguments, never
        // passed through from the model. The projection applies whatever keys it
        // recognises, `postings` among them, so forwarding an object wholesale
        // would make the entry's "description and date only" a comment rather than
        // a constraint.
        ActionKind::TransactionUpdate => {
            let txn_id = args["txn_id"].as_str().unwrap_or_default().to_string();
            let mut changes = serde_json::Map::new();
            if let Some(description) = args["description"].as_str() {
                changes.insert("description".into(), json!(description));
            }
            if let Some(date) = args["date"].as_str() {
                changes.insert("date".into(), json!(date));
            }
            if changes.is_empty() {
                return Err(format!(
                    "{} needs a description or a date to change",
                    action.name
                ));
            }
            Ok(vec![finance_event(
                EventType::TransactionUpdated,
                txn_id.clone(),
                device_id,
                json!({ "txn_id": txn_id, "changes": changes }),
            )])
        }
        ActionKind::TransactionClear => {
            let txn_id = args["txn_id"].as_str().unwrap_or_default().to_string();
            Ok(vec![finance_event(
                EventType::TransactionCleared,
                txn_id.clone(),
                device_id,
                json!({
                    "txn_id": txn_id,
                    "statement_source": args["statement_source"].as_str().unwrap_or_default(),
                    "cleared_date": args["cleared_date"].as_str().unwrap_or_default(),
                }),
            )])
        }
        ActionKind::TaskCreate => {
            let task_id = ulid::Ulid::new().to_string();
            let payload = crate::events::TaskCreatedPayload {
                task_id: task_id.clone(),
                title: text_arg(&args, "title").unwrap_or_default(),
                project_id: text_arg(&args, "project_id"),
                estimate_min: minutes(&args, "estimate_min"),
                due: text_arg(&args, "due"),
                scheduled: day_arg(&args, "scheduled"),
                repeat: text_arg(&args, "repeat"),
                series_id: None,
                hub_id: text_arg(&args, "hub_id"),
                deadline_uid: text_arg(&args, "deadline_uid"),
                note: text_arg(&args, "note"),
            };
            task_event(EventType::TaskCreated, task_id, device_id, &payload)
        }
        ActionKind::TaskUpdate => {
            let clear = args["clear"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .map(|v| serde_json::from_value::<crate::tasks::TaskField>(v.clone()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let payload = crate::events::TaskModifiedPayload {
                task_id: text_arg(&args, "task_id").unwrap_or_default(),
                title: text_arg(&args, "title"),
                project_id: text_arg(&args, "project_id"),
                estimate_min: minutes(&args, "estimate_min"),
                due: text_arg(&args, "due"),
                scheduled: day_arg(&args, "scheduled"),
                repeat: text_arg(&args, "repeat"),
                note: text_arg(&args, "note"),
                clear,
            };
            let changes_nothing = payload.title.is_none()
                && payload.project_id.is_none()
                && payload.estimate_min.is_none()
                && payload.due.is_none()
                && payload.scheduled.is_none()
                && payload.repeat.is_none()
                && payload.note.is_none()
                && payload.clear.is_empty();
            if changes_nothing {
                return Err(format!("{} names nothing to change", action.name));
            }
            let task_id = payload.task_id.clone();
            task_event(EventType::TaskModified, task_id, device_id, &payload)
        }
        ActionKind::TaskComplete | ActionKind::TaskDrop => {
            let (status, actual_min) = match action.kind {
                ActionKind::TaskComplete => {
                    (crate::tasks::TaskStatus::Done, minutes(&args, "actual_min"))
                }
                _ => (crate::tasks::TaskStatus::Dropped, None),
            };
            let payload = crate::events::TaskStatusSetPayload {
                task_id: text_arg(&args, "task_id").unwrap_or_default(),
                status,
                actual_min,
            };
            let task_id = payload.task_id.clone();
            task_event(EventType::TaskStatusSet, task_id, device_id, &payload)
        }
        ActionKind::ProjectCreate => {
            let project_id = ulid::Ulid::new().to_string();
            let payload = crate::events::TaskProjectCreatedPayload {
                project_id: project_id.clone(),
                name: text_arg(&args, "name").unwrap_or_default(),
                course: text_arg(&args, "course"),
                term: text_arg(&args, "term"),
                ends_on: day_arg(&args, "ends_on"),
            };
            task_event(
                EventType::TaskProjectCreated,
                project_id,
                device_id,
                &payload,
            )
        }
        ActionKind::ProjectClose => {
            let payload = crate::events::TaskProjectClosedPayload {
                project_id: text_arg(&args, "project_id").unwrap_or_default(),
            };
            let project_id = payload.project_id.clone();
            task_event(
                EventType::TaskProjectClosed,
                project_id,
                device_id,
                &payload,
            )
        }
        ActionKind::GoalSet => {
            let month = text_arg(&args, "month").ok_or("the goals name no month")?;
            let goals: Vec<String> = args["goals"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .filter_map(Value::as_str)
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty())
                .collect();
            if goals.is_empty() {
                return Err("the goals list is empty".into());
            }
            let payload = crate::planning::goals::MonthGoals {
                month: month.trim().to_string(),
                goals,
            };
            let month = payload.month.clone();
            task_event(EventType::MonthGoalsSet, month, device_id, &payload)
        }
        ActionKind::BlockWhy => {
            let date = day_arg(&args, "date").ok_or("the answers name no day")?;
            let answers = args["answers"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .filter_map(Value::as_str)
                .map(crate::planning::misses::parse_answer)
                .collect::<Result<Vec<_>, String>>()?;
            if answers.is_empty() {
                return Err("the answers list is empty".into());
            }
            let payload = crate::planning::misses::BlockReasons { date, answers };
            task_event(
                EventType::BlockReasonsGiven,
                date.to_string(),
                device_id,
                &payload,
            )
        }
        ActionKind::CalendarAnswer => {
            use crate::events::{CalendarAnswer, CalendarAnsweredPayload};
            let need = |key: &str| text_arg(&args, key).ok_or(format!("the answer has no {key}"));
            let answer = match need("kind")?.as_str() {
                "takes_day" => CalendarAnswer::TakesDay {
                    series: need("series")?,
                    takes_day: need("takes_day")? == "yes",
                },
                "place" => CalendarAnswer::Place {
                    series: need("series")?,
                    place: need("place")?,
                },
                "clash" => {
                    let (a, b, going_to) = (need("a")?, need("b")?, need("going_to")?);
                    if going_to != a && going_to != b {
                        return Err("going_to is one of the two ids".into());
                    }
                    CalendarAnswer::Clash {
                        day: day_arg(&args, "day").ok_or("the clash names no day")?,
                        a,
                        b,
                        going_to,
                    }
                }
                other => return Err(format!("no calendar question of kind {other}")),
            };
            let payload = CalendarAnsweredPayload { answer };
            let key = payload.answer.key();
            task_event(EventType::CalendarAnswered, key, device_id, &payload)
        }
        ActionKind::PersonFact => {
            use crate::people::{Citation, FactRecordedPayload, SourceKind, SourceRef, assistant};
            let person_id = text_arg(&args, "person_id").ok_or("the fact names no person")?;
            let kind = text_arg(&args, "kind")
                .and_then(|k| assistant::fact_kind(&k))
                .ok_or("the fact has no kind")?;
            let line = text_arg(&args, "line").ok_or("the fact has no line")?;
            let as_of = day_arg(&args, "as_of").ok_or("the fact has no date")?;
            let cites = match (text_arg(&args, "quote"), text_arg(&args, "source")) {
                (Some(quote), Some(source)) => {
                    let (kind, id) = assistant::parse_source(&source)?;
                    // Only a journal source carries its own date; the others take the fact's.
                    let date = match kind {
                        SourceKind::Journal => id.parse().unwrap_or(as_of),
                        _ => as_of,
                    };
                    Some(Citation {
                        source: SourceRef { kind, id, date },
                        quote,
                    })
                }
                _ => None,
            };
            let fact_id = ulid::Ulid::new().to_string();
            let payload = FactRecordedPayload {
                fact_id: fact_id.clone(),
                person_id,
                kind,
                line,
                as_of,
                cites,
            };
            task_event(EventType::FactRecorded, fact_id, device_id, &payload)
        }
        ActionKind::PlanSet => {
            let date = day_arg(&args, "date").ok_or("the plan names no date")?;
            // Never built from the local texts: their instants depend on the day's window,
            // which only approval reads. Same guard as note.revise's raw_text.
            let resolved = text_arg(&args, "resolved")
                .ok_or("the plan's times were not worked out at approval")?;
            let blocks: Vec<crate::planning::fit::Block> =
                serde_json::from_str(&resolved).map_err(|e| e.to_string())?;
            let untimed = args["untimed"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .filter_map(Value::as_str)
                .map(crate::planning::plan::parse_untimed)
                .collect::<Result<Vec<_>, _>>()?;
            let payload = crate::planning::plan::AcceptedPlan {
                date,
                blocks,
                untimed,
            };
            Ok(vec![NewEvent {
                id: None,
                event_type: EventType::DayPlanAccepted.to_string(),
                aggregate_id: date.to_string(),
                timestamp: chrono::Utc::now(),
                device_id: device_id.to_string(),
                payload: serde_json::to_value(&payload).map_err(|e| e.to_string())?,
            }])
        }
    }
}

fn text_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

fn day_arg(args: &Value, key: &str) -> Option<chrono::NaiveDate> {
    args.get(key)
        .and_then(Value::as_str)
        .and_then(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
}

/// Envelope for a task or project event, keyed on the task or project it is about.
fn task_event<T: serde::Serialize>(
    event_type: EventType,
    aggregate_id: String,
    device_id: &str,
    payload: &T,
) -> Result<Vec<NewEvent>, ArgError> {
    Ok(vec![NewEvent {
        id: None,
        event_type: event_type.to_string(),
        aggregate_id,
        timestamp: chrono::Utc::now(),
        device_id: device_id.to_string(),
        payload: serde_json::to_value(payload).map_err(|e| e.to_string())?,
    }])
}

/// Envelope for a note event that changes a note the user already has.
///
/// `NewEvent::generic_note_created` exists for the create because the notes
/// command and the importer share it; these have no caller outside this module,
/// so the envelope is built here rather than adding factories nothing else uses.
fn note_event(event_type: EventType, note_id: String, device_id: &str, payload: Value) -> NewEvent {
    NewEvent {
        id: None,
        event_type: event_type.to_string(),
        aggregate_id: note_id,
        timestamp: chrono::Utc::now(),
        device_id: device_id.to_string(),
        payload,
    }
}

/// Envelope for a routine event.
///
/// Routines have no `NewEvent::*` factory — the client's commands build these
/// inline — so the aggregate discipline is applied here instead: a create keys
/// on the identity it just minted, a modify keys on the row it changes.
fn routine_event(
    event_type: EventType,
    aggregate_id: String,
    device_id: &str,
    payload: Value,
) -> NewEvent {
    NewEvent {
        id: None,
        event_type: event_type.to_string(),
        aggregate_id,
        timestamp: chrono::Utc::now(),
        device_id: device_id.to_string(),
        payload,
    }
}

/// Envelope for a ledger or budget event.
///
/// The aggregate differs by action and is not always a transaction id — a
/// budget's aggregate is its category, because `on_budget_set` UPSERTs the row
/// keyed by that. Passing it in rather than deriving it here is what lets the two
/// coexist without a branch that would have to be kept in step with the
/// projection.
fn finance_event(
    event_type: EventType,
    aggregate_id: String,
    device_id: &str,
    payload: Value,
) -> NewEvent {
    NewEvent {
        id: None,
        event_type: event_type.to_string(),
        aggregate_id,
        timestamp: chrono::Utc::now(),
        device_id: device_id.to_string(),
        payload,
    }
}

/// The identities a batched action names, in the order proposed.
///
/// Refuses an empty list rather than yielding one, even though
/// [`validate_args`] has already run and cannot let one through. An action that
/// quietly builds no events would mark its proposal approved, write nothing, and
/// leave the user believing the tick landed — the one failure this path must not
/// have. The redundancy costs a branch; the silence would cost a lie.
fn batch_ids<'a>(
    action: &ActionType,
    args: &'a Value,
    key: &str,
) -> Result<Vec<&'a str>, ArgError> {
    let ids: Vec<&str> = args[key]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if ids.is_empty() {
        return Err(format!("{} names nothing to act on", action.name));
    }
    Ok(ids)
}

fn item_ids<'a>(action: &ActionType, args: &'a Value) -> Result<Vec<&'a str>, ArgError> {
    batch_ids(action, args, "item_ids")
}

fn txn_ids<'a>(action: &ActionType, args: &'a Value) -> Result<Vec<&'a str>, ArgError> {
    batch_ids(action, args, "txn_ids")
}

/// A validated minute count, as the number the payload wants.
///
/// The argument arrives as text — every model-supplied argument does, so that
/// one validator shape covers them all — and `valid_minutes` has already proved
/// it parses.
fn minutes(args: &Value, key: &str) -> Option<u32> {
    args[key].as_str().and_then(|s| s.parse::<u32>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;

    fn all_on() -> ResolvedConfig {
        // Every feature resolves to its default of `on` when nothing is set.
        ResolvedConfig::new(crate::config::ConfigMap::new(), Default::default())
    }

    fn with_feature_off(feature: Feature) -> ResolvedConfig {
        let mut global = crate::config::ConfigMap::new();
        global.insert(feature.key(), crate::config::ConfigValue::Bool(false));
        ResolvedConfig::new(global, Default::default())
    }

    /// The journal invariant. See this module's header — the user is the sole
    /// author of the journal, permanently.
    #[test]
    fn no_action_touches_the_journal() {
        for action in ALL_ACTIONS {
            for produced in action.produces {
                assert!(
                    !NEVER_PROPOSABLE.contains(produced),
                    "{} would author {produced:?}, which the assistant may never propose",
                    action.name
                );
            }
        }
    }

    /// The declaration is only worth checking the guard against if it matches
    /// what the builder does.
    #[test]
    fn declared_events_match_what_is_built() {
        for action in ALL_ACTIONS {
            let built = build_events(action, &sample_args(action), "test-device")
                .expect("sample args should validate");
            let types: Vec<String> = built.iter().map(|e| e.event_type.clone()).collect();
            let declared: Vec<String> = action.produces.iter().map(|t| t.to_string()).collect();
            assert_eq!(types, declared, "{} declares the wrong events", action.name);
        }
    }

    /// Autonomy is Phase G's to grant, and only with the grant events behind it.
    #[test]
    fn every_action_always_asks() {
        for action in ALL_ACTIONS {
            assert_eq!(action.autonomy, Autonomy::AlwaysAsk, "{}", action.name);
        }
    }

    #[test]
    fn names_are_unique_and_prefixed_by_their_type() {
        let mut seen = Vec::new();
        for action in ALL_ACTIONS {
            assert!(!seen.contains(&action.name), "duplicate {}", action.name);
            seen.push(action.name);
            assert!(
                action.name.contains('.'),
                "{} should be `{{type}}.{{operation}}`",
                action.name
            );
        }
    }

    #[test]
    fn a_disabled_feature_hides_its_actions() {
        let config = with_feature_off(Feature::Notes);
        assert!(lookup(&config, "note.create").is_none());
        assert!(available(&config).iter().all(|a| a.name != "note.create"));
    }

    #[test]
    fn unknown_arguments_are_refused_rather_than_dropped() {
        let err = validate_args(
            &NOTE_CREATE,
            &json!({ "title": "t", "body": "b", "tags": "x" }),
        )
        .expect_err("an unknown key must not be silently dropped");
        assert!(err.contains("tags"), "{err}");
    }

    #[test]
    fn an_empty_optional_list_is_dropped_and_an_empty_required_one_refused() {
        let ok = validate_args(
            &PLAN_SET,
            &json!({ "date": "2099-01-01", "blocks": ["14:00-15:30 Essay"], "untimed": [] }),
        )
        .expect("no untimed items is a plan");
        assert!(ok.get("untimed").is_none(), "{ok}");
        let err = validate_args(&GOAL_SET, &json!({ "month": "2099-01", "goals": [] }))
            .expect_err("goals are required");
        assert!(err.contains("goals"), "{err}");
    }

    #[test]
    fn a_missing_required_argument_names_itself() {
        let err = validate_args(&NOTE_CREATE, &json!({ "title": "t" })).expect_err("needs body");
        assert!(err.contains("body"), "{err}");
    }

    #[test]
    fn an_over_long_argument_is_refused() {
        let long = "x".repeat(201);
        let err = validate_args(&NOTE_CREATE, &json!({ "title": long, "body": "b" }))
            .expect_err("over the title ceiling");
        assert!(err.contains("title"), "{err}");
    }

    /// The ceiling counts characters, not bytes — a multi-byte title must not be
    /// refused at a quarter of its declared length.
    #[test]
    fn the_length_ceiling_counts_characters() {
        let title = "é".repeat(200);
        validate_args(&NOTE_CREATE, &json!({ "title": title, "body": "b" }))
            .expect("200 characters is 200 characters");
    }

    /// The journal's empty list is the assertion that matters here, and it is a
    /// product invariant rather than a gap: the user is its sole author. Notes
    /// are checked by name rather than by count so that adding a fourth note
    /// action does not silently pass a test about which ones exist.
    #[test]
    fn for_type_finds_a_types_actions() {
        let config = all_on();
        let names: Vec<&str> = for_type(&config, "note").iter().map(|a| a.name).collect();
        assert_eq!(
            names,
            ["note.create", "note.append", "note.revise", "note.rename"]
        );
        assert!(for_type(&config, "journal").is_empty());
    }

    fn sample_args(action: &ActionType) -> Value {
        match action.kind {
            ActionKind::NoteCreate => json!({ "title": "Renew passport", "body": "Expires May." }),
            ActionKind::NoteAppend => json!({
                "note_id": "01NOTE000000000000000001",
                "added_text": "Booked the appointment for the 3rd.",
            }),
            // Carries `raw_text`, because this is the shape at *approval* —
            // which is the only point `build_events` is reached from. A sample
            // without it would make `declared_events_match_what_is_built` assert
            // over an input the builder is designed to refuse.
            ActionKind::NoteRevise => json!({
                "note_id": "01NOTE000000000000000001",
                "find": "due in May.",
                "replace": "due in June.",
                "raw_text": "Renewal is due in June.",
            }),
            ActionKind::NoteRename => json!({
                "note_id": "01NOTE000000000000000001",
                "title": "Passport renewal",
            }),
            ActionKind::BeliefRecord => json!({
                "statement": "You underestimate how long admin tasks take.",
                "confidence": "medium",
                "evidence": [{ "kind": "journal", "id": "2026-08-14" }],
            }),
            ActionKind::BeliefSupersede => json!({
                "belief_id": "01BELIEF0000000000000001",
                "reason": "Their last four estimates were accurate.",
            }),
            ActionKind::RoutineCreate => json!({
                "name": "Morning",
                "frequency": "daily",
                "steps": ["Stretch, 10"],
            }),
            ActionKind::RoutineAddItem => json!({
                "group_id": "01GROUP00000000000000001",
                "name": "Stretch",
                "estimated_duration_min": "10",
            }),
            ActionKind::RoutineModifyItem => json!({
                "item_id": "01ITEM000000000000000001",
                "estimated_duration_min": "15",
            }),
            // A fixed past day rather than a computed one: the date validator
            // refuses the future, and a literal in the past stays in the past.
            // One item, deliberately: this fixture is what the well-formedness
            // tests run over, and a fixture that also exercises fan-out makes
            // their failures ambiguous. Batching has its own tests below.
            ActionKind::RoutineComplete => json!({
                "item_ids": ["01ITEM000000000000000001"],
                "group_id": "01GROUP00000000000000001",
                "date": "2026-08-14",
                "evidence": [{ "kind": "journal", "id": "2026-08-14" }],
            }),
            ActionKind::RoutineSkip => json!({
                "item_ids": ["01ITEM000000000000000001"],
                "group_id": "01GROUP00000000000000001",
                "date": "2026-08-14",
                "reason": "Travelling.",
            }),
            // Two postings that balance to zero, with real account names. A
            // fixture that did not balance would be refused by the parser, and the
            // well-formedness tests would then be asserting over an error rather
            // than over an event.
            ActionKind::TransactionRecord => json!({
                "entry": "2026-08-14 Coffee at the station\n    \
                          Expenses:Food  4.20 EUR\n    \
                          Assets:Checking  -4.20 EUR\n",
                "evidence": [{ "kind": "document", "id": "01JKDOC0000000000000000001" }],
            }),
            ActionKind::TransactionCategorize => json!({
                "txn_ids": ["01JKTXN0000000000000000001"],
                "category": "Groceries",
            }),
            ActionKind::TransactionTag => json!({
                "txn_id": "01JKTXN0000000000000000001",
                "tags": ["reimbursable", "trip:lisbon"],
            }),
            ActionKind::TransactionUpdate => json!({
                "txn_id": "01JKTXN0000000000000000001",
                "description": "Coffee at Santa Apolónia",
            }),
            ActionKind::TransactionClear => json!({
                "txn_id": "01JKTXN0000000000000000001",
                "statement_source": "chequing-2026-08",
                "cleared_date": "2026-08-16",
            }),
            ActionKind::TaskCreate => json!({
                "title": "ME 641 take-home",
                "due": "2026-12-04 19:00",
                "repeat": "monthly:last",
            }),
            ActionKind::TaskUpdate => json!({
                "task_id": "01TASK000000000000000001",
                "scheduled": "2026-12-03",
                "clear": ["note"],
            }),
            ActionKind::TaskComplete => json!({
                "task_id": "01TASK000000000000000001",
                "actual_min": "150",
            }),
            ActionKind::TaskDrop => json!({ "task_id": "01TASK000000000000000001" }),
            ActionKind::ProjectCreate => json!({
                "name": "ME 641",
                "course": "ME 641",
                "term": "Fall 2026",
            }),
            ActionKind::ProjectClose => json!({ "project_id": "01PROJ000000000000000001" }),
            ActionKind::GoalSet => json!({
                "month": "2026-12",
                "goals": ["Thesis ch. 2 drafted by 1 Dec"],
            }),
            ActionKind::BlockWhy => json!({
                "date": "2026-12-14",
                "answers": ["09:00 estimate", "14:00 interruptions: two calls"],
            }),
            ActionKind::CalendarAnswer => json!({
                "kind": "takes_day",
                "series": "me@example.com/anniv",
                "takes_day": "no",
            }),
            ActionKind::PersonFact => json!({
                "person_id": "so",
                "kind": "work_or_school",
                "line": "Starts at the clinic in January",
                "as_of": "2026-11-19",
                "quote": "she starts at the clinic in January",
                "source": "journal:2026-11-19",
            }),
            ActionKind::PlanSet => json!({
                "date": "2026-11-23",
                "blocks": ["14:00-15:30 Essay draft"],
                "untimed": ["Email the TA (10 min)"],
                "resolved": r#"[{"start":"2026-11-23T19:00:00Z","end":"2026-11-23T20:30:00Z","title":"Essay draft"}]"#,
            }),
        }
    }

    // note.revise

    /// The model's call carries no `raw_text` — it cannot know one — and must
    /// still validate, or the proposal is refused at the moment it is made.
    #[test]
    fn a_revise_proposal_validates_without_its_resolved_body() {
        let args = validate_args(
            &NOTE_REVISE,
            &json!({ "note_id": "01NOTE000000000000000001", "find": "May", "replace": "June" }),
        )
        .expect("the model's own call must validate");
        assert!(
            args.get("raw_text").is_none(),
            "nothing should invent a body here: {args}"
        );
    }

    /// The guard that stops an unresolved proposal from authoring an event. The
    /// two things it prevents are writing an empty body over the note and writing
    /// the anchor as if it were the body.
    #[test]
    fn building_a_revise_without_a_resolved_body_is_refused() {
        let err = build_events(
            &NOTE_REVISE,
            &json!({ "note_id": "01NOTE000000000000000001", "find": "May", "replace": "June" }),
            "d",
        )
        .expect_err("an unresolved revise must not build");
        assert!(err.contains("resolved"), "{err}");
    }

    /// An emptied body is a legal outcome — deleting a note's last line — and
    /// must not read as a resolution that never ran. Blank-and-optional is dropped
    /// for every model-supplied argument, which is exactly why the resolved source
    /// has its own branch in `validate_args`.
    #[test]
    fn a_resolved_body_survives_being_empty() {
        let args = validate_args(
            &NOTE_REVISE,
            &json!({
                "note_id": "01NOTE000000000000000001",
                "find": "gone",
                "raw_text": "",
            }),
        )
        .expect("an empty resolved body is valid");
        assert_eq!(args.get("raw_text").and_then(|v| v.as_str()), Some(""));
        let events = build_events(&NOTE_REVISE, &args, "d").expect("and it must build");
        assert_eq!(events[0].payload["raw_text"], json!(""));
    }

    /// The trap [`ActionParam::verbatim`] exists for. A trimmed `replace` can
    /// come back byte-identical to the `find` it replaces — the splice applies,
    /// the note does not change, and the card says it worked.
    #[test]
    fn a_revise_keeps_the_whitespace_that_is_the_edit() {
        let args = validate_args(
            &NOTE_REVISE,
            &json!({
                "note_id": "01NOTE000000000000000001",
                "find": "- item",
                "replace": "  - item",
            }),
        )
        .unwrap();
        assert_eq!(
            args["replace"], "  - item",
            "indentation is markdown nesting, not decoration"
        );
    }

    /// A resolved body is bounded like every other argument, and the bound sits
    /// far above any note a person or an append loop produces.
    #[test]
    fn a_long_note_still_approves() {
        let body = "x".repeat(150_000);
        let args = validate_args(
            &NOTE_REVISE,
            &json!({
                "note_id": "01NOTE000000000000000001",
                "find": "x",
                "raw_text": body,
            }),
        )
        .expect("a 150k-character note is not a mistake");
        assert_eq!(args["raw_text"].as_str().map(str::len), Some(150_000));
    }

    /// The whole feature refuses rather than guesses, so an anchor the model
    /// left blank cannot be accepted: it would match everywhere.
    #[test]
    fn a_blank_anchor_is_refused() {
        for blank in ["", "   ", "\n"] {
            validate_args(
                &NOTE_REVISE,
                &json!({ "note_id": "01NOTE000000000000000001", "find": blank }),
            )
            .expect_err("a blank anchor must be refused");
        }
    }

    // Routines

    /// Validated by the domain's own parser, not a list re-stated here. The
    /// custom form carries bounds a list cannot express, and a second copy of
    /// those bounds would drift silently.
    #[test]
    fn frequency_is_checked_by_the_real_parser_including_the_custom_bounds() {
        for good in [
            "daily",
            "weekly",
            "biweekly",
            "monthly",
            "custom:2",
            "custom:31",
        ] {
            validate_args(&ROUTINE_CREATE, &json!({ "name": "n", "frequency": good }))
                .unwrap_or_else(|e| panic!("{good} should parse: {e}"));
        }
        for bad in [
            "fortnightly",
            "custom:1",
            "custom:32",
            "custom:x",
            "every day",
        ] {
            let err = validate_args(&ROUTINE_CREATE, &json!({ "name": "n", "frequency": bad }))
                .expect_err("{bad} must be refused");
            assert!(err.contains("frequency"), "{bad}: {err}");
        }
    }

    /// The domain's message reaches the model, so it can fix the value on the
    /// turn it called rather than guessing at a generic refusal.
    #[test]
    fn a_bad_frequency_reports_the_real_bounds() {
        let err = validate_args(
            &ROUTINE_CREATE,
            &json!({ "name": "n", "frequency": "custom:99" }),
        )
        .expect_err("out of bounds");
        assert!(err.contains('2') && err.contains("31"), "{err}");
    }

    #[test]
    fn a_duration_must_be_whole_minutes_within_a_day() {
        let base = json!({ "group_id": "g", "name": "n", "estimated_duration_min": "10" });
        validate_args(&ROUTINE_ADD_ITEM, &base).expect("ten minutes is fine");

        for bad in ["-5", "1441", "ten", "10.5"] {
            let mut args = base.clone();
            args["estimated_duration_min"] = json!(bad);
            assert!(
                validate_args(&ROUTINE_ADD_ITEM, &args).is_err(),
                "{bad} should be refused"
            );
        }
    }

    /// `changes` is free-form JSON on the payload, so it is assembled key by
    /// key here. A model-authored blob would be a write surface wider than the
    /// action declares.
    #[test]
    fn modify_builds_its_changes_from_declared_keys_only() {
        let events = build_events(
            &ROUTINE_MODIFY_ITEM,
            &json!({ "item_id": "i1", "name": "Stretch longer" }),
            "test-device",
        )
        .expect("a rename alone is valid");
        let changes = &events[0].payload["changes"];
        assert_eq!(changes["name"], json!("Stretch longer"));
        assert!(
            changes.get("estimated_duration_min").is_none(),
            "an omitted field must not be written: {changes}"
        );
        assert_eq!(
            events[0].aggregate_id, "i1",
            "modify keys on the row it changes"
        );
    }

    /// A modify with nothing to modify is a no-op event that would still appear
    /// in the user's inbox as a decision to take.
    #[test]
    fn modify_with_no_changes_is_refused() {
        let err = build_events(&ROUTINE_MODIFY_ITEM, &json!({ "item_id": "i1" }), "d")
            .expect_err("nothing to change");
        assert!(err.contains("name"), "{err}");
    }

    /// The model is never asked where a new thing goes: `order` is relative to
    /// a list it cannot see, and a guess against an unknown list is worse than a
    /// predictable position the user can correct.
    #[test]
    fn placement_is_not_something_the_model_supplies() {
        for action in [&ROUTINE_CREATE, &ROUTINE_ADD_ITEM] {
            // `routine.add_item` declares one, resolved at approval and inserted
            // over whatever the model sent; the model still never chooses it.
            assert!(
                !action
                    .params
                    .iter()
                    .any(|p| p.key == "order" && p.source != ParamSource::ResolvedAtApproval),
                "{} must not ask the model for a position",
                action.name
            );
        }
        let events = build_events(&ROUTINE_CREATE, &sample_args(&ROUTINE_CREATE), "d").unwrap();
        assert_eq!(events[0].payload["order"], json!(APPEND_ORDER));
    }

    /// A routine and its steps arrive as one proposal, so building one no
    /// longer needs a second request that knows the new routine's id.
    #[test]
    fn a_routine_is_created_with_its_steps_in_order() {
        let args = json!({
            "name": "Weekday morning",
            "frequency": "daily",
            "steps": ["Stretch, 10", "Shower, 15 min"],
        });
        let events = build_events(&ROUTINE_CREATE, &args, "d").unwrap();
        assert_eq!(events.len(), 3);
        let group = &events[0].aggregate_id;
        let steps: Vec<(&str, u64, u64)> = events[1..]
            .iter()
            .map(|e| {
                assert_eq!(e.payload["group_id"].as_str(), Some(group.as_str()));
                (
                    e.payload["name"].as_str().unwrap(),
                    e.payload["estimated_duration_min"].as_u64().unwrap(),
                    e.payload["order"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(steps, [("Stretch", 10, 0), ("Shower", 15, 1)]);
        assert!(
            validate_args(
                &ROUTINE_CREATE,
                &json!({"name": "x", "frequency": "daily", "steps": ["no minutes"]})
            )
            .is_err()
        );
    }

    /// A completion asserts something happened. The user reads their own
    /// history back as fact, so the proposal has to be able to show what it read
    /// — the same reason `belief.record` carries evidence, applied to a claim
    /// about the world rather than about the user.
    #[test]
    fn a_completion_carries_evidence_and_cannot_source_it_from_the_model() {
        for action in [&ROUTINE_COMPLETE, &ROUTINE_SKIP] {
            assert_eq!(
                evidence_key(action),
                Some("evidence"),
                "{} must carry what it read",
                action.name
            );
            assert!(
                !action
                    .params
                    .iter()
                    .filter(|p| p.is_model_supplied())
                    .any(|p| p.key == "evidence"),
                "{} must not let the model name its own sources",
                action.name
            );
        }
    }

    /// The day comes from what was read, so a model reaching for "today" by
    /// default is the error worth catching — but the hard refusal is the future,
    /// which no record can evidence.
    #[test]
    fn a_completion_day_must_be_a_real_past_date() {
        let base = json!({ "item_ids": ["i1"], "group_id": "g1", "date": "2026-08-14" });
        validate_args(&ROUTINE_COMPLETE, &base).expect("a past day is fine");

        let today = super::super::memory::today();
        let mut same_day = base.clone();
        same_day["date"] = json!(today.format("%Y-%m-%d").to_string());
        validate_args(&ROUTINE_COMPLETE, &same_day).expect("today has happened");

        let mut tomorrow = base.clone();
        tomorrow["date"] = json!(
            (today + chrono::Duration::days(1))
                .format("%Y-%m-%d")
                .to_string()
        );
        let err = validate_args(&ROUTINE_COMPLETE, &tomorrow).expect_err("the future");
        assert!(err.contains("date"), "{err}");

        for bad in ["14/08/2026", "yesterday", "2026-02-30"] {
            let mut args = base.clone();
            args["date"] = json!(bad);
            assert!(
                validate_args(&ROUTINE_COMPLETE, &args).is_err(),
                "{bad} should be refused"
            );
        }
    }

    /// `chrono` accepts `2026-8-14` for `%Y-%m-%d`, and a completion's row id
    /// is `{item_id}-{date}-done` built by concatenation — so an unpadded day
    /// keys a different row than the same tick made in the app, and the app's
    /// undo would leave this one behind. Every date field is checked the same
    /// way so the next one does not decide for itself.
    #[test]
    fn a_day_must_be_spelled_the_way_the_app_spells_it() {
        let loose = validate_args(
            &ROUTINE_COMPLETE,
            &json!({ "item_ids": ["i1"], "group_id": "g1", "date": "2026-8-14" }),
        )
        .expect_err("chrono would take this; the row id must not");
        assert!(loose.contains("date"), "{loose}");

        let belief = validate_args(
            &BELIEF_RECORD,
            &json!({ "statement": "s", "confidence": "low", "review_after": "2026-8-14" }),
        )
        .expect_err("the same rule reaches the belief's date");
        assert!(belief.contains("review_after"), "{belief}");

        validate_args(
            &BELIEF_RECORD,
            &json!({ "statement": "s", "confidence": "low", "review_after": "2027-01-05" }),
        )
        .expect("a review date is allowed to be in the future");
    }

    /// The tick is keyed on `{item_id}-{date}`, so both halves have to reach the
    /// payload intact — a completion that silently lands on the wrong day is
    /// indistinguishable from one the user did not make.
    #[test]
    fn a_completion_lands_on_the_day_it_names() {
        let events = build_events(&ROUTINE_COMPLETE, &sample_args(&ROUTINE_COMPLETE), "d").unwrap();
        assert_eq!(events[0].payload["date"], json!("2026-08-14"));
        assert_eq!(
            events[0].payload["item_id"],
            json!("01ITEM000000000000000001")
        );
        assert_eq!(
            events[0].aggregate_id, "01ITEM000000000000000001",
            "a completion keys on the item it ticks"
        );
        assert!(
            events[0].payload["completed_at"].is_string(),
            "the projection needs a recording timestamp"
        );
    }

    /// The batch is a proposal-layer idea and must not survive into the log:
    /// each event has to be shaped exactly like the one the app writes when the
    /// user ticks that item by hand, or the projection folds two spellings of
    /// the same fact and the app's undo only knows one of them.
    #[test]
    fn a_batch_becomes_one_ordinary_event_per_item() {
        let events = build_events(
            &ROUTINE_COMPLETE,
            &json!({
                "item_ids": ["i1", "i2", "i3"],
                "group_id": "g1",
                "date": "2026-08-14",
            }),
            "d",
        )
        .expect("three items in one proposal");

        assert_eq!(events.len(), 3, "one event per item named");
        let ids: Vec<&str> = events
            .iter()
            .map(|e| e.payload["item_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["i1", "i2", "i3"], "in the order proposed");

        for event in &events {
            assert!(
                event.payload.get("item_ids").is_none(),
                "the plural argument must not reach the payload: {}",
                event.payload
            );
            assert_eq!(event.payload["date"], json!("2026-08-14"));
            assert_eq!(event.payload["group_id"], json!("g1"));
        }
        assert_eq!(
            events[0].aggregate_id, "i1",
            "each event still keys on its own item"
        );
        assert_eq!(events[2].aggregate_id, "i3");

        // One approval, one recording time. Per-item clock reads would order the
        // batch by iteration speed, and this column is a tiebreak.
        let stamps: Vec<&Value> = events.iter().map(|e| &e.payload["completed_at"]).collect();
        assert!(
            stamps.iter().all(|s| *s == stamps[0]),
            "a batch shares one recording timestamp, got {stamps:?}"
        );
    }

    /// The three ways a list can be wrong, each refused loudly rather than
    /// quietly repaired — a batch the model did not mean is a batch the user is
    /// asked to approve.
    #[test]
    fn a_batch_is_bounded_and_refuses_a_repeat() {
        let args = |ids: Value| json!({ "item_ids": ids, "group_id": "g1", "date": "2026-08-14" });

        let bare = validate_args(&ROUTINE_COMPLETE, &args(json!("i1")))
            .expect_err("a lone string is not a list of one");
        assert!(bare.contains("list"), "{bare}");

        let empty =
            validate_args(&ROUTINE_COMPLETE, &args(json!([]))).expect_err("nothing to approve");
        assert!(empty.contains("empty"), "{empty}");

        // Deduplicating would hide the confusion entirely: the completion
        // UPSERT makes the second write a no-op, so a model ticking one item
        // twice looks identical to one ticking it once.
        let repeat = validate_args(&ROUTINE_COMPLETE, &args(json!(["i1", "i2", "i1"])))
            .expect_err("the same item twice");
        assert!(repeat.contains("twice"), "{repeat}");

        let over: Vec<String> = (0..=BATCH_LIMIT).map(|n| format!("i{n}")).collect();
        let too_many =
            validate_args(&ROUTINE_COMPLETE, &args(json!(over))).expect_err("past the limit");
        assert!(too_many.contains(&BATCH_LIMIT.to_string()), "{too_many}");

        let at_limit: Vec<String> = (0..BATCH_LIMIT).map(|n| format!("i{n}")).collect();
        validate_args(&ROUTINE_COMPLETE, &args(json!(at_limit))).expect("the limit is inclusive");
    }

    /// A list element is checked by the same code a lone value is, so a rule
    /// added to one cannot quietly miss the other — and the refusal names the
    /// element, because a batch refused without saying which one is a batch the
    /// model can only fix by guessing.
    #[test]
    fn a_bad_element_is_refused_by_position() {
        let err = validate_args(
            &ROUTINE_COMPLETE,
            &json!({
                "item_ids": ["i1", "x".repeat(65)],
                "group_id": "g1",
                "date": "2026-08-14",
            }),
        )
        .expect_err("the same 64-character ceiling a lone id has");
        assert!(err.contains("item_ids[1]"), "{err}");

        let blank = validate_args(
            &ROUTINE_COMPLETE,
            &json!({ "item_ids": ["i1", "  "], "group_id": "g1", "date": "2026-08-14" }),
        )
        .expect_err("a hole in the list is not a shorter list");
        assert!(blank.contains("item_ids[1]"), "{blank}");
    }

    /// `RoutineItemSkippedPayload` skips serializing `None`, so a reason-less
    /// skip built here has to be shaped like one the app writes — a `null` would
    /// be a second spelling of the same absence.
    #[test]
    fn a_skip_without_a_reason_omits_the_key_rather_than_nulling_it() {
        let events = build_events(
            &ROUTINE_SKIP,
            &json!({ "item_ids": ["i1"], "group_id": "g1", "date": "2026-08-14" }),
            "d",
        )
        .expect("a reason is optional");
        assert!(
            events[0].payload.get("reason").is_none(),
            "got {}",
            events[0].payload
        );

        let with_reason = build_events(&ROUTINE_SKIP, &sample_args(&ROUTINE_SKIP), "d").unwrap();
        assert_eq!(with_reason[0].payload["reason"], json!("Travelling."));
    }

    // Belief-specific rules

    #[test]
    fn a_confidence_outside_the_three_levels_is_refused() {
        let err = validate_args(
            &BELIEF_RECORD,
            &json!({ "statement": "s", "confidence": "0.87" }),
        )
        .expect_err("a number is not one of the three levels");
        assert!(err.contains("low, medium, high"), "{err}");
    }

    #[test]
    fn confidence_is_accepted_case_insensitively_and_stored_lowercased() {
        let out = validate_args(
            &BELIEF_RECORD,
            &json!({ "statement": "s", "confidence": "High" }),
        )
        .expect("`High` means high");
        assert_eq!(out["confidence"], json!("high"));
    }

    /// Evidence is system-filled. The model must not be able to name its own
    /// sources — that is the whole reason the parameter has a separate source.
    #[test]
    fn the_model_is_not_offered_evidence_as_an_argument() {
        let model_keys: Vec<&str> = BELIEF_RECORD
            .params
            .iter()
            .filter(|p| p.is_model_supplied())
            .map(|p| p.key)
            .collect();
        assert!(!model_keys.contains(&"evidence"), "{model_keys:?}");
        assert_eq!(evidence_key(&BELIEF_RECORD), Some("evidence"));
        assert_eq!(evidence_key(&NOTE_CREATE), None);
    }

    /// The stored proposal carries evidence, so re-validation at approval has to
    /// accept it — while still refusing a shape that is not a record reference.
    #[test]
    fn stored_evidence_survives_revalidation_but_a_bad_shape_does_not() {
        validate_args(
            &BELIEF_RECORD,
            &json!({
                "statement": "s", "confidence": "low",
                "evidence": [{ "kind": "note", "id": "01N" }],
            }),
        )
        .expect("a well-formed record reference");

        let err = validate_args(
            &BELIEF_RECORD,
            &json!({
                "statement": "s", "confidence": "low",
                "evidence": [{ "kind": "note" }],
            }),
        )
        .expect_err("an entry with no id is not a citation");
        assert!(err.contains("evidence"), "{err}");
    }

    #[test]
    fn a_belief_with_no_evidence_is_still_well_formed() {
        // It is the user's call at the gate, not ours: an unsupported conclusion
        // shown and declined beats one silently dropped.
        validate_args(
            &BELIEF_RECORD,
            &json!({ "statement": "s", "confidence": "low" }),
        )
        .expect("evidence is not required to be well-formed");
    }

    /// Phase G's job, and it must not arrive by accident here either.
    #[test]
    fn every_action_is_proposed_only_on_request() {
        for action in ALL_ACTIONS {
            assert_eq!(action.trigger, Trigger::OnRequest, "{}", action.name);
        }
    }
}
