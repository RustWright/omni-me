//! Wire types for the Tauri IPC boundary.
//!
//! Hand-mirrored backend types, by design: depending on `omni-me-core` would pull a database
//! driver into the wasm bundle. `serde` on the real payload catches drift on first call.
//! Trip-wire: if drift ever ships to a user, generate this file from the backend types instead.

use serde::{Deserialize, Serialize};

/// A journal entry (one per day). Mirrors `JournalEntryRow` from the backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalEntryItem {
    /// The date this journal is keyed by (YYYY-MM-DD). Also the SurrealDB record id.
    pub id: String,
    pub journal_id: String,
    pub date: String,
    pub raw_text: String,
    pub tags: Vec<String>,
    pub summary: Option<String>,
    pub closed: bool,
    pub complete: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// One day's calendar-widget stats. Mirrors `JournalDayStat` from the backend.
///
/// `raw_text` arrives unprocessed on purpose — the word count is derived here,
/// with the same token-stripping reader the editor footer uses, so the two can
/// never disagree. See the backend type for why it is not counted there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalDayStat {
    pub date: String,
    pub complete: bool,
    #[serde(default)]
    pub closed: bool,
    #[serde(default)]
    pub raw_text: String,
}

/// One value folded onto a document. Mirrors `DocumentFieldRow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentField {
    pub key: String,
    pub value: String,
    /// `parser:<id>` | `model:<name>` | `human`.
    pub source: String,
    /// Not "is this right" — it is "did something check this against a
    /// figure the document states about itself". A model's value is never
    /// verified however plausible it looks, so the UI marks unverified values
    /// rather than hiding the distinction.
    pub verified: bool,
}

impl DocumentField {
    /// Who produced this, in words for a person.
    pub fn origin(&self) -> &str {
        if self.source == "human" {
            "you"
        } else if self.source.starts_with("parser:") {
            "parser"
        } else if self.source.starts_with("model:") {
            "model"
        } else {
            "unknown"
        }
    }
}

/// One archived document. Mirrors `DocumentRow`.
///
/// Almost everything is optional because the projection's columns are: a
/// document can be archived long before anything reads it, and fields extracted
/// on another device can arrive before the archive event itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentItem {
    pub document_id: String,
    pub sha256: Option<String>,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub size: Option<i64>,
    pub archived_at: Option<String>,
    pub ingest_source: Option<String>,
    pub text_source: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub document_date: Option<String>,
    /// The tag set, hoisted from the `tags` field into its own column.
    ///
    /// `None` and `Some(vec![])` are different states and the distinction is
    /// carried deliberately: absent means nothing has ever tagged this document,
    /// empty means a person cleared its tags.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Whether this document was purged on purpose.
    ///
    /// Load-bearing in the detail view: a purged row still carries its
    /// `sha256`, so without this the viewer fetches, gets a 404 and renders
    /// "couldn't load attachment" — which is what a broken archive looks like.
    #[serde(default)]
    pub purged: Option<bool>,
    #[serde(default)]
    pub fields: Option<Vec<DocumentField>>,
    /// The document this one arrived inside. A link, not ownership — an
    /// attachment stays independently listed and searchable.
    #[serde(default)]
    pub parent_document_id: Option<String>,
}

/// One document a purge would remove. Mirrors `purge::PurgeItem`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PurgeItem {
    pub document_id: String,
    pub label: String,
    pub archived_at: Option<String>,
    /// Absent from a server built before it existed; the row then shows `archived_at`.
    #[serde(default)]
    pub counted_from: Option<String>,
    pub ingest_source: Option<String>,
    pub size: Option<i64>,
    /// These bytes stay regardless — something else references the same blob.
    pub bytes_shared: bool,
}

/// What a purge would remove. Mirrors `purge::PurgePreview` plus the token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PurgePreview {
    pub group: String,
    pub items: Vec<PurgeItem>,
    /// Every match, listed or not. `items.len()` can be smaller.
    pub total: usize,
    pub bytes_reclaimable: u64,
    pub bytes_shared: u64,
    /// Hand back with the confirm; the server checks it.
    pub token: String,
    pub listed: usize,
}

impl PurgePreview {
    /// Whether the group is larger than one preview page.
    ///
    /// Matters because the ruling is that every item going is *listed*. When
    /// this is true the confirm covers the listed rows only, and the surface has
    /// to say so rather than implying the whole group went.
    pub fn is_truncated(&self) -> bool {
        self.total > self.listed
    }
}

/// One tag's retention rule. Mirrors `commands::documents::RetentionRule`.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct RetentionRule {
    pub tag: String,
    pub keep_days: u32,
}

/// Documents past their retention, grouped by the tag whose rule decided them.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct RetentionGroup {
    pub tag: String,
    pub keep_days: u32,
    pub count: usize,
    /// The earliest day a member's timer started (`YYYY-MM-DD`).
    pub oldest: Option<String>,
    /// Goes to the purge preview unchanged.
    pub cutoff: String,
}

/// What a purge did. Mirrors `purge::PurgeReport`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PurgeReport {
    pub selected: usize,
    pub purged: usize,
    pub skipped: usize,
    pub failed: usize,
    pub blobs_deleted: usize,
    pub blobs_retained_shared: usize,
    pub bytes_deleted: u64,
}

/// `word` or `word`s, by count.
///
/// Exists because the purge confirm is the last thing read before something
/// irreversible, and "Purge 1 documents" reads as a screen nobody proofread —
/// which is not the impression that button should leave.
pub fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

/// The date half of an RFC3339 timestamp, or the whole string if it has no `T`.
///
/// Lenient on purpose: `archived_at` is written by whichever device filed the
/// document, and a row that renders nothing because its timestamp was shaped
/// unexpectedly is worse than one showing a slightly odd string.
pub fn day_of(timestamp: &str) -> &str {
    timestamp.split_once('T').map_or(timestamp, |(day, _)| day)
}

/// Bytes as a person reads them.
pub fn human_bytes(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    match n {
        0 => "nothing".to_string(),
        n if n < KB => format!("{n} B"),
        n if n < MB => format!("{:.0} KB", n as f64 / KB as f64),
        n if n < GB => format!("{:.1} MB", n as f64 / MB as f64),
        n => format!("{:.2} GB", n as f64 / GB as f64),
    }
}

impl DocumentItem {
    /// Whether this document is an email, and so renders as a message rather
    /// than through the byte-based viewer.
    ///
    /// Keyed on the MIME type, not on `kind`. `kind` comes from field
    /// extraction, which for mail has not run and may never — a check on it
    /// would report every archived email as "not an email".
    pub fn is_email(&self) -> bool {
        self.mime_type.as_deref() == Some("message/rfc822")
    }

    /// What to show in a list. Never an empty row: a document with no title
    /// and no filename is still a real entry and must stay clickable.
    pub fn display_name(&self) -> String {
        match (&self.title, &self.filename) {
            (Some(t), _) if !t.trim().is_empty() => t.clone(),
            (_, Some(f)) if !f.trim().is_empty() => f.clone(),
            _ => format!("Untitled document ({})", self.document_id),
        }
    }

    /// Readings a person has not yet confirmed, and that no oracle checked.
    ///
    /// Tags are excluded: they are labels, not readings, and the panel offers no
    /// way to confirm them, so counting them left documents unchecked forever.
    /// Must match the list filter in `queries::list_documents`.
    pub fn unverified_count(&self) -> usize {
        self.fields
            .as_ref()
            .map(|f| {
                f.iter()
                    .filter(|f| !f.verified && f.key != "tags" && !f.value.is_empty())
                    .count()
            })
            .unwrap_or(0)
    }

    /// Whether the archive can find this by its contents rather than its name.
    pub fn is_searchable_by_content(&self) -> bool {
        !matches!(self.text_source.as_deref(), None | Some("none"))
    }
}

/// A free-form (generic) note. Mirrors `GenericNoteRow` from the backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenericNoteItem {
    pub id: String,
    pub title: String,
    pub raw_text: String,
    pub tags: Vec<String>,
    pub summary: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A routine group. Mirrors `RoutineGroupRow` from the backend.
///
/// Phase 0 dropped `time_of_day` and introduced `order` + a `removed` flag
/// (soft-delete). The frontend filters removed groups out of the default list view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutineGroup {
    pub id: String,
    pub name: String,
    pub frequency: String,
    #[serde(default)]
    pub order_num: i64,
    #[serde(default)]
    pub removed: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// A routine item. Mirrors `RoutineItemRow` from the backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutineItem {
    pub id: String,
    pub group_id: String,
    pub name: String,
    pub estimated_duration_min: i64,
    pub order_num: i64,
    #[serde(default)]
    pub removed: bool,
}

/// A routine completion entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionEntry {
    pub id: String,
    pub item_id: String,
    pub group_id: String,
    pub date: String,
    pub skipped: bool,
    pub reason: Option<String>,
    /// Ticked from a journal line (ruling 127); undone like any tick.
    #[serde(default)]
    pub inferred: Option<bool>,
    #[serde(default)]
    pub source_line: Option<String>,
}

/// Result of a manual sync operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncStatus {
    pub pulled: usize,
    pub pushed: usize,
}

/// Current sync configuration info.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncInfo {
    pub server_url: String,
    pub device_id: String,
    /// Whether this device has a bearer token for the box. The token itself is
    /// never returned — Settings renders state, it does not re-display secrets
    /// (same rule as the LLM key's `has_key`).
    #[serde(default)]
    pub has_server_token: bool,
}

/// Which data this run is pointed at. Drives the non-production banner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeProfile {
    /// True when the app-data root was overridden via `OMNI_DATA_DIR`, i.e. this
    /// build is deliberately NOT on real data.
    #[serde(default)]
    pub non_production: bool,
    pub data_dir: String,
    pub server_url: String,
}

// ── Configuration ───────────────────────────────────────────────────────────
//
// Mirrors of `omni_me_core::config` and `commands::config::ConfigEntryView`.
// This crate is its own wasm workspace and does not depend on `omni-me-core`, so
// the shapes are restated here — the same arrangement `SyncInfo` and
// `RuntimeProfile` already live under. Serde is what keeps them honest: a field
// renamed on one side fails to decode on the other.

/// A configured value. Adjacently tagged, matching core's encoding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ConfigValue {
    Bool(bool),
    Text(String),
    Int(i64),
}

impl ConfigValue {
    /// How the value reads in a settings row.
    pub fn display(&self) -> String {
        match self {
            ConfigValue::Bool(true) => "On".to_string(),
            ConfigValue::Bool(false) => "Off".to_string(),
            ConfigValue::Int(n) => n.to_string(),
            ConfigValue::Text(t) => {
                let mut chars = t.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            }
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            ConfigValue::Int(n) => Some(*n),
            _ => None,
        }
    }
}

/// Which layer supplied the value in effect.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigLayer {
    Device,
    Global,
    Default,
}

/// Which settings section a key renders under.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigGroup {
    Features,
    Appearance,
    /// Retrieval settings the headless agent reads. Rendered here because this is
    /// the only screen there is — the agent runs on a box and has none.
    ///
    /// Mirrors `core::config::ConfigGroup` and must stay exhaustive. The
    /// backend sends this as a field of every `ConfigEntry`; a variant missing
    /// here fails deserialization of the *whole* config list, so one unrecognised
    /// group empties the settings screen rather than hiding one section.
    Assistant,
    /// What the importers keep.
    Archive,
    /// When alerts may interrupt.
    Notifications,
    /// The day's shape the planner works from.
    Planning,
}

/// A feature that can be switched off whole. Mirror of `core::config::Feature`.
///
/// Identified by its config key's wire name rather than by a serde tag: what the
/// frontend receives is a `Vec<ConfigEntry>`, and the key string is what links a
/// row to the feature it switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Feature {
    Journal,
    Notes,
    Routines,
    Finances,
    AutoImport,
    Llm,
    Documents,
    Tasks,
    Planning,
    People,
}

pub const ALL_FEATURES: &[Feature] = &[
    Feature::Journal,
    Feature::Notes,
    Feature::Routines,
    Feature::Finances,
    Feature::AutoImport,
    Feature::Llm,
    Feature::Documents,
    Feature::Tasks,
    Feature::Planning,
    Feature::People,
];

impl Feature {
    pub fn key(self) -> &'static str {
        match self {
            Feature::Journal => "feature.journal",
            Feature::Notes => "feature.notes",
            Feature::Routines => "feature.routines",
            Feature::Finances => "feature.finances",
            Feature::AutoImport => "feature.auto_import",
            Feature::Llm => "feature.llm",
            Feature::Documents => "feature.documents",
            Feature::Tasks => "feature.tasks",
            Feature::Planning => "feature.planning",
            Feature::People => "feature.people",
        }
    }

    /// The inverse of [`Feature::key`].
    ///
    /// Derived from `key()` by walking [`ALL_FEATURES`] rather than written as
    /// a second `match`. The two spellings drifting is exactly the silent failure
    /// [`Features::from_entries`] warns about, and a reversed pair is the easiest
    /// version of it to write and the hardest to see.
    pub fn from_key(key: &str) -> Option<Feature> {
        ALL_FEATURES.iter().copied().find(|f| f.key() == key)
    }
}

/// One review surface with something waiting on it.
///
/// Mirrors `omni_me_core::approvals::PendingApprovals`. `reviewed_at` is a
/// string, not an enum: core sends a feature as its config key
/// (`feature.documents`) or the literal `assistant_inbox`, and an unrecognised
/// value must mean "a surface this build does not know", which
/// [`crate::approvals::tab_of`] turns into no badge rather than a panic.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct PendingApprovals {
    pub reviewed_at: String,
    pub count: usize,
}

/// The features that are on, read once at boot.
///
/// A set rather than a map because "absent" and "off" are the same thing to every
/// caller, and because the empty set is the wrong default — see
/// [`Features::from_entries`] for why an unresolved read reports everything on.
#[derive(Debug, Clone, PartialEq)]
pub struct Features(std::collections::BTreeSet<Feature>);

impl Default for Features {
    /// Everything on, matching core's per-key defaults.
    fn default() -> Self {
        Features(ALL_FEATURES.iter().copied().collect())
    }
}

impl Features {
    /// Read the feature set out of a fetched config list.
    ///
    /// A key the list does not mention, or whose value is not a boolean, counts
    /// as on — the same direction `ResolvedConfig::bool_of` falls back in. A
    /// missing key must never hide a tab: an empty or failed read would blank the
    /// whole app, which looks like data loss rather than a preference.
    pub fn from_entries(entries: &[ConfigEntry]) -> Self {
        Features(
            ALL_FEATURES
                .iter()
                .copied()
                .filter(|f| {
                    entries
                        .iter()
                        .find(|e| e.key == f.key())
                        .and_then(|e| match e.effective {
                            ConfigValue::Bool(b) => Some(b),
                            _ => None,
                        })
                        .unwrap_or(true)
                })
                .collect(),
        )
    }

    pub fn on(&self, feature: Feature) -> bool {
        self.0.contains(&feature)
    }

    pub fn any(&self, features: &[Feature]) -> bool {
        features.iter().any(|f| self.on(*f))
    }
}

/// One configurable key, with both layers exposed so the row can say which one
/// is winning rather than only showing the answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigEntry {
    pub key: String,
    pub label: String,
    pub group: ConfigGroup,
    pub effective: ConfigValue,
    pub layer: ConfigLayer,
    pub global: Option<ConfigValue>,
    pub device: Option<ConfigValue>,
    pub default: ConfigValue,
    pub applies_immediately: bool,
    pub choices: Option<Vec<String>>,
    /// Inclusive bounds for an `Int` key. `#[serde(default)]` so a payload from
    /// a build predating the field still decodes — every other field here is
    /// required, and a missing one would empty the whole settings screen.
    #[serde(default)]
    pub int_range: Option<(i64, i64)>,
}

// ---------------------------------------------------------------------------
// Record types — the declared shape of a record
// ---------------------------------------------------------------------------
//
// Mirrors `core::record_type`. The frontend has no `core` dependency, so the
// shape is restated here; the `#[serde(default)]` attributes must match the
// backend's, or a declaration written by an older build stops decoding.

/// What makes one record of this type distinct from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Identity {
    Date,
}

/// How a property's value is entered and stored. Only prose today; the field
/// exists so adding a kind later is a value change rather than a payload
/// migration on an append-only log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertyKind {
    #[default]
    Text,
}

/// One declared property: the frontmatter key, and how to draw it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropertyDecl {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub kind: PropertyKind,
    #[serde(default)]
    pub required: bool,
}

/// A record type as declared, in declaration order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordType {
    pub name: String,
    pub identity: Identity,
    #[serde(default)]
    pub auto_close: bool,
    #[serde(default)]
    pub properties: Vec<PropertyDecl>,
}

impl RecordType {
    /// Every declared key, in declaration order. This is the set
    /// `split_journal` lifts out of frontmatter; anything else stays in
    /// `legacy_raw` rather than being dropped.
    pub fn property_keys(&self) -> Vec<&str> {
        self.properties.iter().map(|p| p.key.as_str()).collect()
    }
}

/// Build + installation identity, shown in the capture modal so a user can see
/// what a problem report will carry before sending it. Distinct from
/// [`RuntimeProfile`], which is on the render path of a banner drawn on every
/// screen and deliberately carries nothing it does not need.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppContext {
    pub app_version: String,
    pub platform: String,
    pub device_id: String,
    pub server_url: String,
    #[serde(default)]
    pub non_production: bool,
    /// Which app-data root this run is on. Shown in the modal only when
    /// `non_production` is set — on a real run the path is noise.
    #[serde(default)]
    pub data_dir: String,
}

/// Dry run of an Obsidian export — what it would overwrite, before it does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportPreview {
    pub target: String,
    pub would_overwrite: Vec<String>,
    pub overwrite_count: usize,
    pub total_files: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimezoneInfo {
    pub timezone: String,
    pub is_override: bool,
}

/// LLM processing result from the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmResult {
    pub tags: Vec<String>,
    pub tasks: Vec<TaskResult>,
    pub dates: Vec<DateResult>,
    pub expenses: Vec<ExpenseResult>,
    pub summary: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskResult {
    pub description: String,
    pub priority: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DateResult {
    pub date: String,
    pub context: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpenseResult {
    pub amount: f64,
    pub currency: String,
    pub description: String,
}

/// 4-state sync status reported by the background debouncer/retry loop.
/// Matches `SyncStatus` exposed by the Phase 2 `get_sync_status` Tauri command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SyncState {
    #[default]
    Idle,
    Syncing,
    Retrying,
    Error,
}

/// Mirrors `core::sync::SyncStatusSnapshot` — the full payload returned by
/// the `get_sync_status` Tauri command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusSnapshot {
    pub status: SyncState,
    pub retry_attempt: u32,
    pub last_error: Option<String>,
}

impl Default for SyncStatusSnapshot {
    fn default() -> Self {
        Self {
            status: SyncState::Idle,
            retry_attempt: 0,
            last_error: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Obsidian import / export
// ---------------------------------------------------------------------------

/// Mirrors backend `commands::import::PreviewRow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportPreviewRow {
    pub path: String,
    pub relative_path: String,
    /// One of `"journal"`, `"generic"`, `"error"`.
    pub kind: String,
    pub key: String,
    pub tags: Vec<String>,
    pub body_preview: String,
    pub body_len: usize,
    pub has_legacy_properties: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportPreviewSummary {
    pub root: String,
    pub rows: Vec<ImportPreviewRow>,
    pub journal_count: usize,
    pub generic_count: usize,
    pub error_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportCommitSummary {
    pub journal_created: usize,
    pub generic_created: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptedImportRow {
    pub path: String,
    pub kind: String,
    pub override_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportSummary {
    pub target: String,
    pub journal_written: usize,
    pub generic_written: usize,
    pub errors: Vec<String>,
}

// ---------------------------------------------------------------------------
// Capture / extraction (Phase 3.1+)
// ---------------------------------------------------------------------------

/// Single extracted posting line. Amount is wire-side string (server uses
/// `rust_decimal::serde::str`); frontend never does math on it — just display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractedPostingView {
    #[serde(default)]
    pub account_hint: Option<String>,
    pub commodity: String,
    pub amount: String,
    #[serde(default)]
    pub line_label: Option<String>,
}

/// Content-addressable attachment metadata. Mirrors `core::events::AttachmentRef`.
/// Populated server-side by `/documents/extract?attach=true`; the UI threads it
/// through `TransactionForm` → `record_transaction` so it lives on the event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub sha256: String,
    pub filename: String,
    pub mime_type: String,
    pub size: u64,
    /// Must stay in step with core's: serde drops an unknown field, so leaving it out here
    /// silently unlinks every captured transaction from its archive document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
}

/// Frontend view of `core::extraction::ExtractionResult` — fields normalised
/// to wire-friendly types (string amounts, ISO date strings) so the UI doesn't
/// pull in `rust_decimal` or `chrono`. Carries the server-minted
/// `AttachmentRef` when the request was made with `attach=true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractedDraft {
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub postings: Vec<ExtractedPostingView>,
    #[serde(default)]
    pub total: Option<String>,
    pub confidence: f64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub attachment: Option<AttachmentRef>,
    /// What `core::extraction::verify` found wrong with this draft. Shown on
    /// the confirm form: `confidence` already carries the penalty, but a bare
    /// number does not tell the user which field to look at.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// `confidence` came in under the server's threshold.
    #[serde(default)]
    pub needs_review: bool,
    /// Set when an archive capture was a receipt and went to Finances review.
    #[serde(default)]
    pub proposed_batch_id: Option<String>,
}

/// Single posting line in a TransactionDraft submission. Mirrors the wire
/// shape of `core::events::Posting` after `DisplayFromStr` serialization:
/// `amount` is the decimal-as-string the backend's `serde_with` adapter
/// expects, and `tags` are flat strings (Tag::Bare / Tag::KeyValue both
/// roundtrip through `Display`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostingInput {
    pub account: String,
    pub commodity: String,
    pub amount: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Frontend → backend submission for `record_transaction` command. Matches
/// the JSON shape of `commands::budget::TransactionDraft`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransactionFormDraft {
    pub date: String,
    pub description: String,
    pub postings: Vec<PostingInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<AttachmentRef>,
    /// Filled from a model's reading, so the backend holds its date to the review rule.
    #[serde(default)]
    pub from_reading: bool,
}

// ---------------------------------------------------------------------------
// Auto-import observability (Phase 3.9) — mirrors server's SourceStatusView.
// ---------------------------------------------------------------------------

/// Wire shape returned by the server's `/auto_import/status` route. The
/// `health` string is one of "unknown" | "healthy" | "stale" | "degraded";
/// the UI maps it to a colored badge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoImportSourceView {
    pub name: String,
    #[serde(default)]
    pub last_tick_at: Option<String>,
    /// Last tick outcome — tagged enum on the wire:
    /// `{ "kind": "not_yet_run" }` |
    /// `{ "kind": "success", "summary": { "fetched": N, "appended": N, … } }` |
    /// `{ "kind": "failure", "error": "..." }`.
    pub last_outcome: serde_json::Value,
    pub interval_secs: u64,
    pub health: String,
    /// Authentication state — tagged enum on the wire:
    /// `{ "kind": "active" }` | `{ "kind": "needs_reauth", "reason": "..." }`.
    /// Drives the inline "Reconnect" affordance. `#[serde(default)]` (→ `Null`)
    /// keeps pre-Step-2b mocks/servers parseable; the UI treats `Null`/missing
    /// `kind` as active.
    #[serde(default)]
    pub auth_state: serde_json::Value,
    /// Whether the source supports interactive re-auth (only the brokerage subprocess
    /// source does today). Gates whether the Reconnect button/OTP field render.
    #[serde(default)]
    pub reauth_capable: bool,
    /// Whether the user has paused this source (runtime off-switch, #367). When
    /// true the row shows a "Paused" state + a Resume action instead of Pause;
    /// the source keeps its config but does not auto-poll. `#[serde(default)]`
    /// keeps older-server snapshots parseable (→ not paused).
    #[serde(default)]
    pub paused: bool,
}

/// `GET /jobs`: every job on the contract, plus the ones not on it yet.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct JobsView {
    pub jobs: Vec<JobView>,
    #[serde(default)]
    pub pending: Vec<PendingJobView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingJobView {
    pub title: String,
    pub shape: String,
    pub host: String,
}

/// One job's declaration and its recent record. `health` is one of
/// "unknown" | "healthy" | "degraded" | "needs_user".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobView {
    pub name: String,
    pub title: String,
    pub shape: String,
    /// `{ "kind": "poll", "detail": "..." }` and the other trigger kinds.
    pub trigger: serde_json::Value,
    pub host: String,
    pub off_switch: String,
    pub failure: JobFailureView,
    pub output: JobOutputView,
    #[serde(default)]
    pub model: Option<JobModelView>,
    pub health: String,
    #[serde(default)]
    pub latest: Vec<JobRunView>,
    pub runs_24h: usize,
    pub failures_24h: usize,
    pub cost_micros_24h: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobFailureView {
    pub retry: String,
    pub alert_needs_user: bool,
    #[serde(default)]
    pub alert_failing_hours: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobOutputView {
    pub lands_in: String,
    pub tier: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobModelView {
    pub seats: Vec<JobSeatView>,
    pub budget: String,
    pub permission: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobSeatView {
    pub role: String,
    pub purpose: String,
    pub effort: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRunView {
    pub id: String,
    pub subject: String,
    pub started_at: String,
    pub ended_at: String,
    /// `{ "kind": "success" }` | `{ "kind": "failure", "error": .. }` |
    /// `{ "kind": "needs_user", "reason": .. }`.
    pub outcome: serde_json::Value,
    #[serde(default)]
    pub counts: std::collections::BTreeMap<String, u64>,
    pub spend: JobSpendView,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct JobSpendView {
    pub calls: u32,
    pub cost_micros: u64,
    pub unpriced_calls: u32,
}

/// Captured payload from an Android share-target SEND intent (Phase 3.3).
/// `MainActivity.kt` writes bytes + meta to filesDir; `take_pending_share_intent`
/// reads + clears them and ships the pair up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingShareCapture {
    pub mime: String,
    pub filename: String,
    pub size: u64,
    pub bytes: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Auto-import batch review (Phase 3.10.6)
// ---------------------------------------------------------------------------

/// Frontend view of one draft transaction inside a pending batch. Mirrors
/// `core::events::DraftTransaction` after JSON serialisation — dates as
/// `YYYY-MM-DD` strings, postings as the same `PostingInput` shape used by
/// the manual capture form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftTransactionView {
    pub external_id: String,
    pub date: String,
    pub description: String,
    pub postings: Vec<PostingInput>,
}

/// One photo of a capture, in the order taken. Mirrors the Tauri command's
/// `CapturePage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturePageInput {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub filename: Option<String>,
}

/// A draft the reviewer edited before committing. Mirrors
/// `core::events::DraftCorrection`; `index` is the row's position in the batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftCorrectionInput {
    pub index: usize,
    pub date: String,
    pub description: String,
    pub postings: Vec<PostingInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingBatchView {
    pub batch_id: String,
    pub source: String,
    pub dedup_key: String,
    pub fetched_at: String,
    pub draft_postings: Vec<DraftTransactionView>,
    #[serde(default)]
    pub source_metadata: Option<serde_json::Value>,
    /// Earlier proposals about the same order that this one displaced.
    #[serde(default)]
    pub superseded: Option<serde_json::Value>,
    /// Set when the order this describes already has a committed or dismissed
    /// batch. Committing this one adds transactions; it changes nothing already
    /// in the books.
    #[serde(default)]
    pub revises_batch_id: Option<String>,
}

/// Frontend mirror of `core::db::queries::TxnFilter`. All fields optional;
/// blank strings get normalized to None by the backend before the WHERE
/// clause builds, so empty inputs don't need pre-trimming here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TxnFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

impl TxnFilter {
    /// True when no axis is set — used to skip the "clear filters" UI and
    /// to suppress the "filtered" badge on the list header.
    pub fn is_empty(&self) -> bool {
        self.date_from.is_none()
            && self.date_to.is_none()
            && self.account.is_none()
            && self.tag.is_none()
            && self.category.is_none()
    }
}

/// Frontend mirror of `commands::budget::TransactionView`. The `postings` and
/// `attachment` fields land as `serde_json::Value` because the backend stores
/// them as SurrealDB FLEXIBLE objects and routes through `into_json_value()` —
/// see the doc-comment in `commands::budget`. List views project a friendlier
/// shape inline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransactionView {
    pub id: String,
    pub date: String,
    pub description: String,
    pub postings: serde_json::Value,
    #[serde(default)]
    pub attachment: Option<serde_json::Value>,
    pub category: Option<String>,
    #[serde(default)]
    pub tags_top: Vec<String>,
    pub cleared: bool,
    pub statement_source: Option<String>,
    pub cleared_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitBatchResult {
    pub events_appended: usize,
    pub txns_recorded: usize,
    pub fx_recorded: bool,
}

/// One commodity holding on an account. Mirrors
/// `core::balances::CommodityBalance`. Quantity arrives as a string so the
/// frontend doesn't need a Decimal dep — display-only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommodityBalanceView {
    pub commodity: String,
    pub quantity: String,
    pub value_in_base: Option<String>,
}

/// Per-account summary for the Accounts screen (Phase 4.4). Mirrors
/// `core::balances::AccountSummary`. `total_in_base` and `value_in_base` are
/// `None` when no FX rate is available for a commodity in the journal — the
/// UI renders an em-dash in that case.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountSummaryView {
    pub account: String,
    pub display_name: Option<String>,
    pub balances: Vec<CommodityBalanceView>,
    pub total_in_base: Option<String>,
}

/// One tag-value slice of the Accounts drill-down (per institution / product).
/// Mirrors `commands::budget::AccountTagGroupView`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountTagGroupView {
    pub value: String,
    pub balances: Vec<CommodityBalanceView>,
    pub total_in_base: Option<String>,
}

/// Full per-account tag breakdown returned by `account_tag_breakdown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountTagBreakdownView {
    pub account: String,
    pub group_by: String,
    pub groups: Vec<AccountTagGroupView>,
}

/// One month's income / spending bucket. Mirrors
/// `core::dashboard::MonthlyTrendBucket` with Decimals stringified.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonthlyTrendBucketView {
    pub month: String,
    pub income: String,
    pub spending: String,
}

/// One confirmed recurring obligation. Mirrors
/// `core::dashboard::RecurringObligation`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecurringObligationView {
    pub pattern_id: String,
    pub vendor: String,
    pub amount: String,
    pub commodity: String,
    pub cadence_days: u32,
}

/// R1 dashboard payload (Phase 4.5 + 4.6). Mirrors
/// `core::dashboard::DashboardSummary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardSummaryView {
    pub base_currency: String,
    pub net_worth_in_base: Option<String>,
    pub unmatched_balance: Option<String>,
    pub unmatched_count: u64,
    pub monthly_buckets: Vec<MonthlyTrendBucketView>,
    pub recurring: Vec<RecurringObligationView>,
}

/// One net-worth-history point. Mirrors `commands::budget::NetWorthPointView`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetWorthPointView {
    /// `YYYY-MM-DD` boundary date.
    pub date: String,
    /// Net worth in base currency at that boundary; `None` when nothing was
    /// convertible yet.
    pub net_worth_in_base: Option<String>,
}

/// Net-worth-over-time series for the Overview hero chart. Mirrors
/// `commands::budget::NetWorthSeriesView`. The last point equals the live
/// net-worth number (same journal + roster/Unmatched policy).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetWorthSeriesView {
    pub base_currency: String,
    /// Echoed range key (`1m`/`3m`/`6m`/`1y`/`ytd`/`all`).
    pub range: String,
    pub points: Vec<NetWorthPointView>,
}

/// One row from the `budgets` projection. Mirrors `core::db::queries::BudgetRow`
/// (Phase 5.1). `id` is the category path; `amount` is the per-period target
/// as a decimal string; `period` is one of `"weekly"` / `"biweekly"` /
/// `"monthly"` / `"custom:N"` and parses through `core::budget::period_to_days`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetRow {
    pub id: String,
    pub amount: String,
    pub period: String,
    pub removed: bool,
}

/// Actual-vs-planned snapshot for one budget over its current period window
/// (Phase 5.2). Mirrors `commands::budget::BudgetProgressView`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetProgress {
    pub category: String,
    pub period: String,
    pub period_start: String,
    pub period_end: String,
    pub target: String,
    pub actual: String,
    pub percent_used: f64,
    pub over_budget: bool,
}

/// One row from the `recurring_patterns` projection, parsed into a clean
/// shape (Phase 5.4). Mirrors `commands::budget::RecurringPatternView`.
/// `status` is one of `"detected"` / `"confirmed"` / `"dismissed"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecurringPattern {
    pub pattern_id: String,
    pub status: String,
    pub vendor: String,
    pub amount: String,
    pub commodity: String,
    pub cadence_days: u32,
    pub occurrences: u32,
    pub first_seen: Option<String>,
    pub last_seen: Option<String>,
}

/// Result of a recurring-pattern scan. Mirrors
/// `commands::budget::ScanRecurringResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanRecurringResult {
    pub detected: usize,
    pub new_emitted: usize,
    pub already_tracked: usize,
}

/// Result of a Summit chequing CSV import. Mirrors
/// One line the parser refused to read. Mirrors
/// `commands::budget::SkippedLineView`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedLineView {
    pub line_no: usize,
    pub raw: String,
    pub reason: String,
}

/// `commands::budget::ImportStatementResult` — one shape for every statement
/// format, CSV export or rendered PDF alike.
///
/// Empty `blockers` does not mean verified. A format carrying no balance
/// and declaring no totals has nothing to fail, so it clears the gate by
/// offering no gate — `verifiability` carries that distinction in words, and
/// the UI must show it rather than inferring a clean bill from an empty list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportStatementResult {
    pub imported: usize,
    /// True when nothing was written because the statement did not check out.
    /// `imported: 0` alone is ambiguous — an empty statement produces it too.
    pub refused: bool,
    pub skipped_zero_rows: usize,
    pub skipped: Vec<SkippedLineView>,
    pub structural: usize,
    pub rows_parsed: usize,
    pub closing_balance: Option<String>,
    pub blockers: Vec<String>,
    pub verifiability: String,
}

/// Compact preview for one side of a reconciliation pair (Phase 5.7).
/// Mirrors `commands::budget::ReconciliationTxnPreview`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconciliationTxnPreview {
    pub txn_id: String,
    pub date: String,
    pub description: String,
    pub unmatched_amount: String,
    pub unmatched_commodity: String,
    pub statement_source: Option<String>,
    pub origin: String,
    pub accounts: Vec<String>,
    pub suggested_category: Option<String>,
}

/// One reconciliation candidate pair with inline previews. Mirrors
/// `commands::budget::MatchCandidateView`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchCandidateView {
    pub primary_id: String,
    pub secondary_id: String,
    pub score: f64,
    pub days_apart: u32,
    pub description_similarity: f64,
    pub clears_statement: bool,
    pub primary: ReconciliationTxnPreview,
    pub secondary: ReconciliationTxnPreview,
}

/// Result of a balance check (Phase 5.8). Mirrors
/// `commands::budget::BalanceCheckView`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalanceCheckView {
    pub account: String,
    pub commodity: String,
    pub cleared_total: String,
    pub statement_balance: String,
    pub discrepancy: String,
    pub ok: bool,
}

// ---------------------------------------------------------------------------
// Phase 6.2 / 6.3 — hledger journal import.
//
// Wire-shape mirrors of the Tauri command DTOs in
// `tauri-app/src-tauri/src/commands/journal_import.rs`. Kept here so views
// can compose them without crate-crossing imports.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalImportAccountStats {
    pub account: String,
    pub transaction_count: usize,
    pub posting_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalImportPosting {
    pub account: String,
    pub commodity: String,
    pub amount: String,
    pub fx_quote: Option<String>,
    pub fx_rate: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalImportSampleTxn {
    pub source_index: usize,
    pub txn_id: String,
    pub date: String,
    pub description: String,
    pub postings: Vec<JournalImportPosting>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalImportParseError {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalImportPreview {
    pub root: String,
    pub files_parsed: usize,
    pub total_bytes: usize,
    pub transactions_count: usize,
    pub per_account: Vec<JournalImportAccountStats>,
    pub commodities: Vec<String>,
    pub sample_transactions: Vec<JournalImportSampleTxn>,
    pub parse_errors: Vec<JournalImportParseError>,
    pub balance_failures: Vec<String>,
    pub already_imported_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalImportPlan {
    pub accounts_to_drop: Vec<String>,
    pub account_renames: std::collections::HashMap<String, String>,
    pub apply_a2_rewriter: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalImportResult {
    pub committed_count: usize,
    pub skipped_existing_count: usize,
    pub dropped_count: usize,
    pub balance_failures: Vec<String>,
    pub parse_errors: Vec<JournalImportParseError>,
    pub a2_rewrites: usize,
}

// --- Assistant (Phase D-1) ---

/// A conversation in the thread list.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AssistantThread {
    pub thread_id: String,
    /// Taken from the thread's opening question. `None` only while that question
    /// has not synced to this device yet.
    pub title: Option<String>,
    pub created_at: String,
    pub last_message_at: String,
    pub message_count: i64,
    #[serde(default)]
    pub archived: bool,
}

/// A record an answer actually opened, for the citation links under it.
///
/// `title` is always `None` off the wire — the event deliberately does not
/// freeze one, so a renamed record still cites correctly. Resolve the display
/// name locally; see `docs`/`assistant::answer::records_read`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecordCitation {
    /// `journal`, `note`, `routine`.
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
}

/// What an answer cost and how it ended.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct AssistantUsage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
    /// Billed and rate-limited separately, and were ~95% of output on the
    /// baseline model — folded into a total it would misstate both cost and
    /// where the time went.
    #[serde(default)]
    pub reasoning_tokens: u32,
}

/// One turn of a conversation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AssistantMessage {
    pub message_id: String,
    pub thread_id: String,
    /// `user` or `assistant`.
    pub role: String,
    /// `None` on an answer that failed, exhausted its turns, or was skipped as
    /// stale — `stopped` says which, and `detail` may carry the reason.
    pub text: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    /// `answered` | `turn_budget` | `failed` | `stale`.
    #[serde(default)]
    pub stopped: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub elapsed_ms: Option<i64>,
    #[serde(default)]
    pub verbs: Option<Vec<String>>,
    #[serde(default)]
    pub records_read: Option<Vec<RecordCitation>>,
    #[serde(default)]
    pub usage: Option<AssistantUsage>,
    /// True when the agent raised this question on the user's behalf rather than
    /// the user typing it.
    ///
    /// Worth showing. An answer to something you never asked, rendered
    /// identically to one you did, is the difference between a check-in and the
    /// assistant appearing to have opinions out of nowhere.
    #[serde(default)]
    pub scheduled: Option<bool>,
}

impl AssistantMessage {
    pub fn is_user(&self) -> bool {
        self.role == "user"
    }

    /// Whether the assistant raised this itself, on a schedule.
    pub fn is_scheduled(&self) -> bool {
        self.scheduled.unwrap_or(false)
    }

    /// The sentence to show in place of an answer that never arrived.
    ///
    /// Returns `None` for a normal answer. Every other ending gets prose rather
    /// than a status code, because `turn_budget` on screen tells a person
    /// nothing about what to do next.
    pub fn failure_note(&self) -> Option<String> {
        match self.stopped.as_deref() {
            None | Some("answered") => None,
            Some("turn_budget") => Some(
                "The assistant ran out of steps before it finished. Try asking for one thing at a time."
                    .into(),
            ),
            Some("stale") => Some(
                "This question sat unanswered too long, so the assistant skipped it. Ask again to retry."
                    .into(),
            ),
            Some("failed") => Some(match self.detail.as_deref() {
                Some(why) if !why.trim().is_empty() => format!("The assistant could not answer: {why}"),
                _ => "The assistant could not answer this one.".into(),
            }),
            // An ending this build does not know about. Say so plainly rather
            // than rendering a blank bubble — a new `stopped` variant shipping
            // from another device must not read as the app hanging.
            Some(other) => Some(format!("The assistant stopped early ({other}).")),
        }
    }
}

/// One conversation, with whether it is still waiting on an answer.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AssistantThreadView {
    pub messages: Vec<AssistantMessage>,
    /// The `message_id` of the question still waiting, if any. Computed in
    /// `core` so this screen and the agent's sweep cannot disagree about it.
    #[serde(default)]
    pub pending: Option<String>,
    #[serde(default)]
    pub pending_since: Option<String>,
}

/// What `ask_assistant` hands back.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AssistantAsked {
    pub thread_id: String,
    pub message_id: String,
}

/// Where a day plan stands (rulings 98, 117). `Other` is a state a newer build added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Proposed,
    Accepted,
    Superseded,
    Skipped,
    Lapsed,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotKind {
    Block,
    Event,
    Travel,
    #[serde(other)]
    Other,
}

/// One row of a day's timeline; times are local `HH:MM`, formatted by core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanSlot {
    pub kind: SlotKind,
    pub from: String,
    pub to: String,
    pub title: String,
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub moved: bool,
    /// The Plan view only, on today's blocks (ruling 93).
    #[serde(default)]
    pub timer: Option<SlotTimer>,
}

/// A block's timer as core worked it out; the view only lays it out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotTimer {
    pub state: TimerShown,
    #[serde(default)]
    pub line: Option<String>,
    /// Unix seconds, sent back by the controls.
    pub block_start: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimerShown {
    Ready,
    Running,
    Paused,
    Stopped,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitLine {
    pub text: String,
    pub over: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DueItem {
    pub title: String,
    pub when: String,
    pub overdue: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UntimedItem {
    pub title: String,
    pub minutes: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayHead {
    pub date: String,
    pub weekday: String,
    pub label: String,
    #[serde(default)]
    pub window: Option<String>,
    #[serde(default)]
    pub all_day: Vec<String>,
    #[serde(default)]
    pub notices: Vec<String>,
}

/// What the chat shows for one `plan.set` proposal (ruling 117).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanCard {
    pub proposal_id: String,
    pub status: PlanStatus,
    pub drafted: String,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub replaced_at: Option<String>,
    pub day: DayHead,
    pub slots: Vec<PlanSlot>,
    pub untimed: Vec<UntimedItem>,
    #[serde(default)]
    pub fit: Option<FitLine>,
    pub coming_due: Vec<DueItem>,
    #[serde(default)]
    pub unread: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TodayView {
    pub day: DayHead,
    pub now: String,
    pub slots: Vec<PlanSlot>,
    pub now_at: usize,
    pub blocks_done: usize,
    pub untimed: Vec<UntimedItem>,
    #[serde(default)]
    pub fit: Option<FitLine>,
    #[serde(default)]
    pub free: Option<String>,
    pub pending: bool,
    pub due: Vec<DueItem>,
    /// Where today's newest plan was proposed; a tapped row opens chat there.
    #[serde(default)]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeekRow {
    pub date: String,
    pub day: String,
    pub free_min: i64,
    #[serde(default)]
    pub planned_min: Option<i64>,
    pub hours: String,
    pub all_day: Vec<String>,
    pub due: Vec<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
}

/// A block a reminder's Start began (ruling 93).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartedBlock {
    pub title: String,
    /// `14:15–15:45`, local.
    pub when: String,
}

/// The read-only view beside chat (ruling 110).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanView {
    pub today: TodayView,
    pub week_title: String,
    pub week: Vec<WeekRow>,
    /// "November goals".
    #[serde(default)]
    pub goals_title: String,
    #[serde(default)]
    pub goals: Vec<String>,
}

/// One row of the People tab. Mirror of `core::people::view::PersonRow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonRow {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provisional: bool,
    #[serde(default)]
    pub about: Option<String>,
    #[serde(default)]
    pub last: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeopleList {
    pub total: usize,
    pub rows: Vec<PersonRow>,
    #[serde(default)]
    pub removed: Vec<RemovedPerson>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemovedPerson {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactLine {
    pub line: String,
    pub source: String,
}

/// What Undo or "Wrong?" does. Sent back as it came; the frontend never builds one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersonUndo {
    Answer {
        mention_id: String,
    },
    Wrong {
        mention_id: String,
        person_id: String,
    },
    Address {
        address: String,
        person_id: String,
    },
    Exclusion {
        mention_id: String,
        person_id: String,
    },
    Fact {
        fact_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonDecision {
    pub text: String,
    pub by: String,
    #[serde(default)]
    pub guessed: bool,
    pub undo: PersonUndo,
}

/// The person view (ruling 120). Mirror of `core::people::view::PersonView`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonView {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provisional: bool,
    #[serde(default)]
    pub also: Vec<String>,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub last: Option<String>,
    #[serde(default)]
    pub facts: Vec<FactLine>,
    #[serde(default)]
    pub appears: Option<String>,
    #[serde(default)]
    pub mentions: Vec<MentionLine>,
    #[serde(default)]
    pub decisions: Vec<PersonDecision>,
}

/// One place they came up, behind "Appears in". Mirror of `core::people::view::MentionLine`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MentionLine {
    pub source: String,
    pub line: String,
}

/// The evening people questions. Mirror of `core::people::questions::Questions`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PeopleQuestions {
    pub open: usize,
    #[serde(default)]
    pub cards: Vec<QuestionCard>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionCard {
    #[serde(default)]
    pub key: String,
    pub picker: bool,
    pub heading: String,
    pub source: String,
    #[serde(default)]
    pub email: bool,
    #[serde(default)]
    pub lapses_tonight: bool,
    #[serde(default)]
    pub confirms_address: bool,
    pub rows: Vec<QuestionRow>,
}

impl QuestionCard {
    pub fn done(&self) -> bool {
        self.rows.iter().all(|r| r.answered.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionRow {
    pub mention_id: String,
    pub name: String,
    pub line: String,
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default)]
    pub candidates: Vec<PersonChoice>,
    #[serde(default)]
    pub answered: Option<String>,
    #[serde(default)]
    pub more: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonChoice {
    pub person_id: String,
    pub name: String,
    #[serde(default)]
    pub context: String,
}

/// One tap on a question card. Mirror of `core::people::questions::Reply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeopleReply {
    Person {
        mention_id: String,
        person_id: String,
    },
    NewPerson {
        mention_id: String,
    },
    DontKnow {
        mention_id: String,
    },
    Spelling {
        mention_id: String,
        person_id: String,
        typo: bool,
    },
    Undo {
        mention_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PeopleReplyOutcome {
    #[serde(default)]
    pub ask_spelling: bool,
}

/// Something the assistant has offered to do, waiting on the user.
///
/// Nothing has happened when one of these exists. The assistant has no write
/// path — accepting it here is what authors the change.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AssistantProposal {
    pub proposal_id: String,
    pub thread_id: String,
    pub message_id: String,
    /// `{type}.{operation}`, e.g. `note.create`.
    pub action: String,
    pub args: serde_json::Value,
    /// The assistant's one-sentence reason, written to stand alone — the inbox
    /// shows it without the conversation around it.
    pub rationale: String,
    /// What the action declared when it was proposed, not now.
    pub reversible: bool,
    pub created_at: String,
    /// `None` while waiting. `approved` | `rejected`, or a value a newer build
    /// wrote — any value at all means it is no longer in the inbox.
    #[serde(default)]
    pub decision: Option<String>,
}

/// What a reply actually did, from its suggestions rather than its prose: ruling
/// 18 (RULINGS.md). A long thread once produced "done ✅" for four actions
/// with no tool calls; this line is built by the app, so it cannot be talked into
/// agreeing.
pub fn reply_outcome(proposals: &[AssistantProposal]) -> String {
    let carried = proposals
        .iter()
        .filter(|p| p.decision.as_deref() == Some("approved"))
        .count();
    let waiting = proposals.iter().filter(|p| p.is_pending()).count();
    let declined = proposals.len() - carried - waiting;
    let parts: Vec<String> = [
        (carried, "Carried out"),
        (waiting, "Waiting for you"),
        (declined, "Declined"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, label)| format!("{label}: {n}"))
    .collect();
    if parts.is_empty() {
        "No changes made in this reply.".to_string()
    } else {
        parts.join(" · ")
    }
}

impl AssistantProposal {
    pub fn is_pending(&self) -> bool {
        self.decision.is_none()
    }

    /// What accepting this would do, in the user's words rather than the
    /// action's name.
    ///
    /// Falls back to the raw action name for anything this build does not
    /// recognise. A proposal made by a newer build must render as *something* a
    /// person can decide on — a blank card is the one outcome that makes the
    /// inbox unusable.
    pub fn summary(&self) -> String {
        let arg = |key: &str| self.args.get(key).and_then(|v| v.as_str());
        match self.action.as_str() {
            "note.create" => match arg("title") {
                Some(title) => format!("Create a note: {title}"),
                None => "Create a note".to_string(),
            },
            // No title in the arguments — they carry the note's identity, not its
            // name — so the summary says what kind of change it is and the
            // rationale names the note. The added text is the detail.
            "note.append" => "Add to an existing note".to_string(),
            "note.revise" => "Change text in an existing note".to_string(),
            "note.rename" => match arg("title") {
                Some(title) => format!("Rename a note to: {title}"),
                None => "Rename a note".to_string(),
            },
            "belief.record" => "Remember something about you".to_string(),
            "belief.supersede" => "Retire something it believed".to_string(),
            "routine.create" => match (arg("name"), arg("frequency")) {
                (Some(name), Some(freq)) => format!("Create a {} routine: {name}", readable(freq)),
                (Some(name), None) => format!("Create a routine: {name}"),
                _ => "Create a routine".to_string(),
            },
            "routine.add_item" => match arg("name") {
                Some(name) => format!("Add to a routine: {name}"),
                None => "Add something to a routine".to_string(),
            },
            "routine.modify_item" => "Change an item in a routine".to_string(),
            // The day is the decision here — the rest of the card is the
            // evidence for it — so it goes in the line the user scans. The count
            // goes beside it because one proposal may tick several items, and a
            // card that hides how many is asking for an approval the user has
            // not actually given.
            "routine.complete" => match (self.batch_size(), arg("date")) {
                (n, Some(date)) if n > 1 => format!("Mark {n} routine items done on {date}"),
                (_, Some(date)) => format!("Mark a routine item done on {date}"),
                (n, None) if n > 1 => format!("Mark {n} routine items done"),
                _ => "Mark a routine item done".to_string(),
            },
            "routine.skip" => match (self.batch_size(), arg("date")) {
                (n, Some(date)) if n > 1 => format!("Mark {n} routine items skipped on {date}"),
                (_, Some(date)) => format!("Mark a routine item skipped on {date}"),
                (n, None) if n > 1 => format!("Mark {n} routine items skipped"),
                _ => "Mark a routine item skipped".to_string(),
            },
            // The entry itself is the detail; the summary says what kind of
            // change it is, because a date-and-payee line lifted out of the
            // hledger text would read as though that were the whole proposal.
            "transaction.record" => "Add a transaction to the ledger".to_string(),
            // The category is the decision and the count is how much of the
            // ledger it moves — a card that hides the count is asking for an
            // approval the user has not given. Same rule as `routine.complete`.
            "transaction.categorize" => match (self.batch_size(), arg("category")) {
                (n, Some(c)) if n > 1 => format!("File {n} transactions under {c}"),
                (_, Some(c)) => format!("File a transaction under {c}"),
                (n, None) if n > 1 => format!("Categorise {n} transactions"),
                _ => "Categorise a transaction".to_string(),
            },
            // "Replace" out loud, not "tag". Tagging overwrites the whole set,
            // so a card reading "add a tag" would describe a different and safer
            // operation than the one being approved.
            "transaction.tag" => "Replace the tags on a transaction".to_string(),
            "transaction.update" => "Correct a transaction's details".to_string(),
            // Names the statement in the line the user scans: this action asserts
            // that an authority agreed, and which authority is the whole claim.
            "transaction.clear" => match arg("statement_source") {
                Some(s) => format!("Mark a transaction reconciled against {s}"),
                None => "Mark a transaction reconciled".to_string(),
            },
            // Ruling 134: the whole set for the month, replacing any before it.
            "goal.set" => match arg("month").and_then(month_name) {
                Some(month) => format!("Set the goals for {month}"),
                None => "Set the month's goals".to_string(),
            },
            "block.why" => "Record why blocks ran long or short".to_string(),
            // The person's id is opaque; the rationale names them (ruling 128).
            "person.fact" => "Record a fact about someone".to_string(),
            other => other.to_string(),
        }
    }

    /// How many items a batched action names, or `0` when it names none as a
    /// list.
    ///
    /// Zero for a pre-batching card with a singular `item_id`, on purpose: callers then say "a
    /// routine item", which is true. Do not count the singular key as 1.
    fn batch_size(&self) -> usize {
        // Both keys, because the two batched actions name different things —
        // `item_ids` for a routine, `txn_ids` for the ledger. Checked rather than
        // parameterised so a caller cannot ask the wrong key and be told zero,
        // which reads as "one item" and understates the batch.
        ["item_ids", "txn_ids"]
            .iter()
            .filter_map(|k| self.args.get(*k))
            .filter_map(|v| v.as_array())
            .map(Vec::len)
            .max()
            .unwrap_or(0)
    }

    /// The records the assistant had open when it proposed this.
    ///
    /// System-filled at proposal time and never model-authored, so it is the
    /// one part of the card that cannot be talked into existence. An action that
    /// does not take evidence returns empty, which the card must distinguish
    /// from an action that takes it and got none.
    pub fn evidence(&self) -> Vec<EvidenceRef> {
        self.args
            .get("evidence")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    /// Whether the action's case rests on what it read, so a card with no evidence must say so.
    /// Only `transaction.record` and `transaction.clear`: categorising and tagging judge an
    /// existing row, and warning on them would teach the user to scroll past the warning.
    pub fn cites_evidence(&self) -> bool {
        matches!(
            self.action.as_str(),
            "belief.record"
                | "routine.complete"
                | "routine.skip"
                | "transaction.record"
                | "transaction.clear"
        )
    }

    /// What the assistant is proposing, in enough detail to decide on.
    ///
    /// Falls back to the raw arguments for an action this build does not know,
    /// rather than showing nothing. A proposal from a newer build must still be
    /// decidable — an empty card is the one outcome that makes the inbox useless.
    pub fn detail(&self) -> Option<String> {
        let arg = |key: &str| self.args.get(key).and_then(|v| v.as_str());
        match self.action.as_str() {
            "note.create" => return arg("body").map(str::to_string),
            // The added text is the whole decision — what the note already
            // says is not being changed, so showing only this is showing all of
            // it. A card that summarised instead would hide the thing approving
            // actually writes.
            "note.append" => return arg("added_text").map(str::to_string),
            // Both halves, labelled, and never just the replacement. The old
            // text is what makes this checkable: the card is the only place anyone
            // sees *what is being overwritten* before it is, and a card showing
            // only the new wording is an approval given without the comparison.
            // Not `raw_text` — the resolved body is not in these arguments (the
            // app fills it when the user accepts), and showing a whole note here
            // would bury the two lines that are actually the decision.
            "note.revise" => {
                let find = arg("find")?;
                return Some(match arg("replace") {
                    Some(replace) => format!("Replacing:\n{find}\n\nWith:\n{replace}"),
                    None => format!("Deleting:\n{find}"),
                });
            }
            // The new title is already the summary line.
            "note.rename" => return None,
            "belief.record" => {
                let statement = arg("statement")?;
                return Some(match arg("confidence") {
                    Some(c) => format!("{statement}\n\nHow sure it is: {c}"),
                    None => statement.to_string(),
                });
            }
            "belief.supersede" => return arg("reason").map(str::to_string),
            "routine.add_item" => {
                return arg("estimated_duration_min").map(|m| format!("About {m} minutes"));
            }
            "routine.modify_item" => {
                let mut parts = Vec::new();
                if let Some(name) = arg("name") {
                    parts.push(format!("New wording: {name}"));
                }
                if let Some(minutes) = arg("estimated_duration_min") {
                    parts.push(format!("New estimate: {minutes} minutes"));
                }
                return (!parts.is_empty()).then(|| parts.join("\n"));
            }
            "routine.skip" => return arg("reason").map(|r| format!("Reason given: {r}")),
            // The date is already in the summary and the evidence renders as its
            // own row, so there is nothing left to add — and a line repeating
            // either would make the card look like it says more than it does.
            // The steps are what is being approved, so each is shown as written.
            "routine.create" => {
                let steps = self.args.get("steps")?.as_array()?;
                let lines: Vec<String> = steps
                    .iter()
                    .filter_map(|s| s.as_str())
                    .enumerate()
                    .map(|(i, s)| {
                        format!(
                            "{}. {} min",
                            i + 1,
                            s.trim().trim_end_matches("min").trim_end()
                        )
                    })
                    .collect();
                return (!lines.is_empty()).then(|| lines.join("\n"));
            }
            "routine.complete" => return None,
            // The postings verbatim, never a summary of them. The amounts and
            // the accounts *are* the proposal, and a card that rendered "about
            // €4" would be asking for approval of a number the user never saw.
            "transaction.record" => return arg("entry").map(str::to_string),
            "transaction.tag" => {
                let tags = self.args.get("tags")?.as_array()?;
                let listed: Vec<&str> = tags.iter().filter_map(|t| t.as_str()).collect();
                // Says what the *end state* is, because tagging replaces. An
                // empty list is a real proposal — it clears every tag — and it is
                // the one case a bare list would render as blank space.
                return Some(if listed.is_empty() {
                    "Removing every tag it has.".to_string()
                } else {
                    format!("Its tags afterwards: {}", listed.join(", "))
                });
            }
            "transaction.update" => {
                let mut parts = Vec::new();
                if let Some(description) = arg("description") {
                    parts.push(format!("New description: {description}"));
                }
                if let Some(date) = arg("date") {
                    parts.push(format!("New date: {date}"));
                }
                return (!parts.is_empty()).then(|| parts.join("\n"));
            }
            "transaction.clear" => return arg("cleared_date").map(|d| format!("Cleared on {d}")),
            // The category is in the summary and the identities are opaque ULIDs
            // that mean nothing to a reader; the rationale is what carries this.
            "transaction.categorize" => return None,
            "goal.set" | "block.why" => {
                let key = if self.action == "goal.set" {
                    "goals"
                } else {
                    "answers"
                };
                let items = self.args.get(key)?.as_array()?;
                let lines: Vec<&str> = items.iter().filter_map(|g| g.as_str()).collect();
                return (!lines.is_empty()).then(|| lines.join("\n"));
            }
            "person.fact" => {
                let line = arg("line")?;
                return Some(match (arg("quote"), arg("source")) {
                    (Some(q), Some(s)) => {
                        // Spaced as the record was (a ticket's columns); the check ignores spacing.
                        let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
                        format!("{line}\nFrom {}: \"{q}\"", fact_source(s, arg("as_of")))
                    }
                    _ => format!("{line}\nAs you said in chat"),
                });
            }
            _ => {}
        }
        // An action this build does not know: show its arguments verbatim so the
        // card is still something a person can weigh up.
        let obj = self.args.as_object()?;
        let rendered: Vec<String> = obj
            .iter()
            .map(|(key, value)| match value.as_str() {
                Some(text) => format!("{key}: {text}"),
                None => format!("{key}: {value}"),
            })
            .collect();
        (!rendered.is_empty()).then(|| rendered.join("\n"))
    }
}

/// A fact's citation as the person view's chip reads it: `email:<id>` as "email · 1 Nov".
/// A journal source carries its own date; a task or email takes the fact's `as_of`, as core
/// does. A kind this build does not know is shown verbatim rather than guessed at.
fn fact_source(source: &str, as_of: Option<&str>) -> String {
    let Some((kind, id)) = source.split_once(':') else {
        return source.to_string();
    };
    let date = match kind {
        "journal" => Some(id),
        "email" | "task" => as_of,
        _ => return source.to_string(),
    };
    match date.and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()) {
        Some(d) => format!("{kind} · {}", d.format("%-d %b")),
        None => kind.to_string(),
    }
}

/// `2026-12` as "December 2026"; `None` for anything else.
fn month_name(month: &str) -> Option<String> {
    chrono::NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d")
        .ok()
        .map(|d| d.format("%B %Y").to_string())
}

/// A routine frequency as a person says it.
///
/// `custom:N` is the wire form and must never reach the screen as-is — it is
/// the app's encoding, not language. An unrecognised value is shown verbatim
/// rather than guessed at.
fn readable(frequency: &str) -> String {
    match frequency {
        "daily" => "daily".to_string(),
        "weekly" => "weekly".to_string(),
        "biweekly" => "fortnightly".to_string(),
        "monthly" => "monthly".to_string(),
        other => match other.strip_prefix("custom:") {
            Some(n) => format!("every {n} days"),
            None => other.to_string(),
        },
    }
}

/// One record a belief was drawn from.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EvidenceRef {
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
}

/// A lasting conclusion the assistant drew and the user accepted.
///
/// Nothing here was written by the assistant alone — every belief went through
/// the approval gate, which is what makes the set auditable rather than merely
/// visible.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Belief {
    pub belief_id: String,
    pub statement: String,
    /// `low` | `medium` | `high`, or anything a newer build recorded.
    pub confidence: String,
    pub recorded_at: String,
    #[serde(default)]
    pub review_after: Option<String>,
    /// The records the assistant had actually opened. May be empty — an
    /// unsupported conclusion is shown as unsupported rather than hidden.
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
    /// `None` while it still holds.
    #[serde(default)]
    pub superseded_at: Option<String>,
    #[serde(default)]
    pub superseded_reason: Option<String>,
}

impl Belief {
    pub fn is_live(&self) -> bool {
        self.superseded_at.is_none()
    }

    /// How well supported it is, in words a person can act on.
    ///
    /// Falls through to the raw value rather than guessing. A confidence this
    /// build does not know was recorded by a newer one, and showing it verbatim
    /// is honest where silently calling it "low" would be a lie about the record.
    pub fn confidence_label(&self) -> String {
        match self.confidence.as_str() {
            "high" => "Well supported".to_string(),
            "medium" => "Some support".to_string(),
            "low" => "Thin evidence".to_string(),
            other => other.to_string(),
        }
    }
}

/// How one action has fared at the approval gate, and whether it is granted.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ActionRecord {
    pub action: String,
    pub approved: u32,
    pub rejected: u32,
    /// Still waiting. Not evidence either way.
    pub pending: u32,
    /// Whether the assistant may currently do this without asking.
    pub granted: bool,
    /// Whether it can be undone. An irreversible action can never be granted.
    pub reversible: bool,
}

impl ActionRecord {
    pub fn decided(&self) -> u32 {
        self.approved + self.rejected
    }

    /// Share of decided proposals that were approved, or `None` when none have
    /// been decided.
    ///
    /// `None` rather than zero: "never used" and "always rejected" are
    /// opposite facts, and one number cannot say both.
    pub fn approval_rate(&self) -> Option<f64> {
        let decided = self.decided();
        (decided > 0).then(|| f64::from(self.approved) / f64::from(decided))
    }

    /// The evidence, as a sentence rather than a bare ratio.
    pub fn evidence_label(&self) -> String {
        match self.approval_rate() {
            None => "Never proposed yet".to_string(),
            Some(rate) => format!(
                "You accepted {} of {} ({:.0}%)",
                self.approved,
                self.decided(),
                rate * 100.0
            ),
        }
    }

    /// Whether it makes sense to offer the toggle at all.
    pub fn can_be_granted(&self) -> bool {
        self.reversible
    }
}

#[cfg(test)]
mod action_record_tests {
    use super::*;

    fn record(approved: u32, rejected: u32, reversible: bool) -> ActionRecord {
        ActionRecord {
            action: "note.create".into(),
            approved,
            rejected,
            pending: 0,
            granted: false,
            reversible,
        }
    }

    #[test]
    fn an_unused_action_says_so_rather_than_showing_zero_percent() {
        assert_eq!(record(0, 0, true).evidence_label(), "Never proposed yet");
        assert_eq!(record(0, 0, true).approval_rate(), None);
    }

    #[test]
    fn the_evidence_reads_as_a_count_and_a_share() {
        assert_eq!(
            record(3, 1, true).evidence_label(),
            "You accepted 3 of 4 (75%)"
        );
    }

    /// A pending proposal must not move the number — it is not evidence yet.
    #[test]
    fn pending_proposals_do_not_count() {
        let mut r = record(2, 0, true);
        r.pending = 5;
        assert_eq!(r.decided(), 2);
        assert_eq!(r.evidence_label(), "You accepted 2 of 2 (100%)");
    }

    /// `custom:N` is the wire encoding, not language. It must never reach a
    /// card as-is.
    #[test]
    fn a_custom_frequency_reads_as_words_not_as_its_encoding() {
        assert_eq!(readable("custom:3"), "every 3 days");
        assert_eq!(readable("biweekly"), "fortnightly");
        assert_eq!(readable("daily"), "daily");
        // Unrecognised: shown verbatim rather than guessed at.
        assert_eq!(readable("whenever"), "whenever");
    }

    /// The published rule, at the surface that offers the choice.
    #[test]
    fn an_irreversible_action_is_not_grantable() {
        assert!(!record(9, 0, false).can_be_granted());
        assert!(record(0, 9, true).can_be_granted());
    }
}

#[cfg(test)]
mod belief_tests {
    use super::*;

    fn belief(confidence: &str) -> Belief {
        Belief {
            belief_id: "b1".into(),
            statement: "You underestimate admin tasks.".into(),
            confidence: confidence.into(),
            recorded_at: "2026-09-10T00:00:00Z".into(),
            review_after: None,
            evidence: Vec::new(),
            superseded_at: None,
            superseded_reason: None,
        }
    }

    #[test]
    fn the_three_levels_read_as_prose() {
        assert_eq!(belief("high").confidence_label(), "Well supported");
        assert_eq!(belief("medium").confidence_label(), "Some support");
        assert_eq!(belief("low").confidence_label(), "Thin evidence");
    }

    /// A value from a newer build must show as itself, not be flattened into one
    /// of ours — that would misreport what is actually in the log.
    #[test]
    fn an_unknown_confidence_is_shown_verbatim() {
        assert_eq!(belief("certain").confidence_label(), "certain");
    }

    #[test]
    fn any_supersession_timestamp_retires_it() {
        let mut b = belief("low");
        assert!(b.is_live());
        b.superseded_at = Some("2026-09-11T00:00:00Z".into());
        assert!(!b.is_live());
    }
}

#[cfg(test)]
mod proposal_tests {
    use super::*;

    fn proposal(action: &str, args: serde_json::Value) -> AssistantProposal {
        AssistantProposal {
            proposal_id: "p1".into(),
            thread_id: "t1".into(),
            message_id: "m1".into(),
            action: action.into(),
            args,
            rationale: "because".into(),
            reversible: true,
            created_at: "2026-09-10T00:00:00Z".into(),
            decision: None,
        }
    }

    #[test]
    fn a_fact_card_shows_the_line_and_what_it_cites() {
        let cited = proposal(
            "person.fact",
            serde_json::json!({
                "person_id": "so", "kind": "work_or_school", "line": "Starts at the clinic",
                "as_of": "2026-11-19", "quote": "starts at the clinic", "source": "journal:2026-11-19",
            }),
        );
        assert_eq!(cited.summary(), "Record a fact about someone");
        assert_eq!(
            cited.detail().as_deref(),
            Some("Starts at the clinic\nFrom journal · 19 Nov: \"starts at the clinic\"")
        );
        let email = proposal(
            "person.fact",
            serde_json::json!({
                "person_id": "so", "line": "Flying to Toronto", "as_of": "2026-11-01",
                "quote": "ET 552      ADDIS ABABA,\n   TORONTO ON", "source": "email:01ABCDEF",
            }),
        );
        assert_eq!(
            email.detail().as_deref(),
            Some("Flying to Toronto\nFrom email · 1 Nov: \"ET 552 ADDIS ABABA, TORONTO ON\""),
            "no raw id, and the record's column spacing collapsed"
        );
        let unknown = proposal(
            "person.fact",
            serde_json::json!({ "person_id": "so", "line": "x", "quote": "q", "source": "call:9" }),
        );
        assert_eq!(unknown.detail().as_deref(), Some("x\nFrom call:9: \"q\""));
        let said = proposal(
            "person.fact",
            serde_json::json!({ "person_id": "so", "line": "Tall, glasses" }),
        );
        assert_eq!(
            said.detail().as_deref(),
            Some("Tall, glasses\nAs you said in chat")
        );
    }

    #[test]
    fn a_goals_card_names_the_month_and_lists_the_goals() {
        let p = proposal(
            "goal.set",
            serde_json::json!({ "month": "2026-12", "goals": ["Thesis ch. 3", "Run twice a week"] }),
        );
        assert_eq!(p.summary(), "Set the goals for December 2026");
        assert_eq!(
            p.detail().as_deref(),
            Some("Thesis ch. 3\nRun twice a week")
        );
        let odd = proposal(
            "goal.set",
            serde_json::json!({ "month": "Dec", "goals": [] }),
        );
        assert_eq!(odd.summary(), "Set the month's goals");
        assert_eq!(odd.detail(), None);
    }

    #[test]
    fn a_block_why_card_lists_each_answer() {
        let p = proposal(
            "block.why",
            serde_json::json!({ "date": "2026-12-14", "answers": ["09:00 estimate", "14:00 interruptions: two calls"] }),
        );
        assert_eq!(p.summary(), "Record why blocks ran long or short");
        assert_eq!(
            p.detail().as_deref(),
            Some("09:00 estimate\n14:00 interruptions: two calls")
        );
    }

    #[test]
    fn a_note_proposal_reads_as_what_it_would_do() {
        let p = proposal(
            "note.create",
            serde_json::json!({ "title": "Renew passport", "body": "Expires May." }),
        );
        assert_eq!(p.summary(), "Create a note: Renew passport");
        assert_eq!(p.detail().as_deref(), Some("Expires May."));
    }

    /// A note proposal missing its title must not render an empty heading.
    #[test]
    fn a_note_proposal_without_a_title_still_says_what_it_is() {
        let p = proposal("note.create", serde_json::json!({ "body": "b" }));
        assert_eq!(p.summary(), "Create a note");
    }

    #[test]
    fn a_routine_proposal_reads_as_a_sentence() {
        let p = proposal(
            "routine.create",
            serde_json::json!({ "name": "Morning", "frequency": "custom:3" }),
        );
        assert_eq!(p.summary(), "Create a every 3 days routine: Morning");
        assert_eq!(p.detail(), None);
        let with_steps = proposal(
            "routine.create",
            serde_json::json!({ "name": "Morning", "frequency": "daily", "steps": ["Stretch, 10", "Shower, 15 min"] }),
        );
        assert_eq!(
            with_steps.detail().as_deref(),
            Some("1. Stretch, 10 min\n2. Shower, 15 min")
        );

        let item = proposal(
            "routine.add_item",
            serde_json::json!({ "name": "Stretch", "estimated_duration_min": "10" }),
        );
        assert_eq!(item.summary(), "Add to a routine: Stretch");
        assert_eq!(item.detail().as_deref(), Some("About 10 minutes"));
    }

    /// A newer build's proposal still renders decidably: raw action name, arguments verbatim.
    /// The stand-in name must be one no action will ever take, or the test goes hollow.
    #[test]
    fn an_unknown_action_still_renders_a_decidable_card() {
        let p = proposal(
            "future.thing",
            serde_json::json!({ "target": "x", "count": 3 }),
        );
        assert_eq!(p.summary(), "future.thing");
        let detail = p.detail().expect("some detail");
        assert!(detail.contains("target: x"), "{detail}");
        assert!(detail.contains("count: 3"), "{detail}");
    }

    /// The count is how much of the ledger moves, so it goes in the line the
    /// user scans. A card reading "File a transaction under Groceries" while
    /// authoring twelve is asking for an approval they did not give.
    #[test]
    fn a_categorize_proposal_says_how_many_transactions_it_moves() {
        let many = proposal(
            "transaction.categorize",
            serde_json::json!({ "txn_ids": ["t1", "t2", "t3"], "category": "Groceries" }),
        );
        assert_eq!(many.summary(), "File 3 transactions under Groceries");

        let one = proposal(
            "transaction.categorize",
            serde_json::json!({ "txn_ids": ["t1"], "category": "Groceries" }),
        );
        assert_eq!(one.summary(), "File a transaction under Groceries");
    }

    /// Tagging replaces, and the card has to say so both ways round.
    ///
    /// Wording it as an addition would describe a safer operation than the one
    /// being approved, and an empty list — which clears every tag — is a real
    /// proposal that must not render as blank space.
    #[test]
    fn a_tag_proposal_states_the_end_state_including_the_empty_one() {
        let p = proposal(
            "transaction.tag",
            serde_json::json!({ "txn_id": "t1", "tags": ["reimbursable"] }),
        );
        assert_eq!(p.summary(), "Replace the tags on a transaction");
        assert_eq!(
            p.detail().as_deref(),
            Some("Its tags afterwards: reimbursable")
        );

        let cleared = proposal(
            "transaction.tag",
            serde_json::json!({ "txn_id": "t1", "tags": [] }),
        );
        assert_eq!(
            cleared.detail().as_deref(),
            Some("Removing every tag it has."),
            "clearing every tag must read as a change, not as an empty card"
        );
    }

    /// 🔴 The two ledger actions that assert rather than label must say what they
    /// rest on — and `transaction.clear` must name the statement in the summary,
    /// because which authority agreed *is* the claim.
    #[test]
    fn the_asserting_ledger_actions_are_held_to_their_evidence() {
        let clear = proposal(
            "transaction.clear",
            serde_json::json!({
                "txn_id": "t1",
                "statement_source": "chequing-2026-08",
                "cleared_date": "2026-08-16",
            }),
        );
        assert_eq!(
            clear.summary(),
            "Mark a transaction reconciled against chequing-2026-08"
        );
        assert!(clear.cites_evidence());
        assert!(proposal("transaction.record", serde_json::json!({})).cites_evidence());

        // And the ones that do not. Making a category proposal apologise for
        // having no citation teaches the user to scroll past the warning on the
        // cards where it means something.
        assert!(!proposal("transaction.categorize", serde_json::json!({})).cites_evidence());
        assert!(!proposal("transaction.tag", serde_json::json!({})).cites_evidence());
    }

    /// The postings are the proposal. A summarised amount would be an approval
    /// of a number the user never saw.
    #[test]
    fn a_record_proposal_shows_the_postings_verbatim() {
        let entry =
            "2026-08-14 Coffee\n    Expenses:Food  4.20 EUR\n    Assets:Checking  -4.20 EUR";
        let p = proposal("transaction.record", serde_json::json!({ "entry": entry }));
        assert_eq!(p.summary(), "Add a transaction to the ledger");
        assert_eq!(p.detail().as_deref(), Some(entry));
    }

    /// The day is the decision, so it belongs in the line the user scans —
    /// not folded into a detail block they may not open.
    #[test]
    fn a_completion_proposal_leads_with_the_day_it_claims() {
        let p = proposal(
            "routine.complete",
            serde_json::json!({
                "item_ids": ["i1"],
                "group_id": "g1",
                "date": "2026-08-14",
                "evidence": [{ "kind": "journal", "id": "2026-08-14" }],
            }),
        );
        assert_eq!(p.summary(), "Mark a routine item done on 2026-08-14");
        // Nothing more to say: the date is in the summary and the evidence
        // renders as its own row.
        assert_eq!(p.detail(), None);
        assert_eq!(p.evidence().len(), 1);
        assert!(p.cites_evidence());
    }

    /// A skip's reason is what makes it a decision rather than an untouched
    /// item, so it has to be on the card.
    #[test]
    fn a_skip_proposal_shows_the_reason_given() {
        let p = proposal(
            "routine.skip",
            serde_json::json!({
                "item_ids": ["i1"],
                "group_id": "g1",
                "date": "2026-08-14",
                "reason": "Travelling.",
            }),
        );
        assert_eq!(p.summary(), "Mark a routine item skipped on 2026-08-14");
        assert_eq!(p.detail().as_deref(), Some("Reason given: Travelling."));
    }

    /// An append card must show the text it would write, in full. What the
    /// note already says is not changing, so the added text *is* the decision —
    /// and it is the one part the user cannot check by remembering the note.
    #[test]
    fn an_append_card_shows_exactly_what_would_be_written() {
        let p = proposal(
            "note.append",
            serde_json::json!({
                "note_id": "01NOTE000000000000000001",
                "added_text": "Booked the appointment for the 3rd.",
            }),
        );
        assert_eq!(p.summary(), "Add to an existing note");
        assert_eq!(
            p.detail().as_deref(),
            Some("Booked the appointment for the 3rd."),
            "the added text is the decision, not a preview of it"
        );
        assert!(
            !p.cites_evidence(),
            "an append stands on its own wording, like a note"
        );

        let renamed = proposal(
            "note.rename",
            serde_json::json!({ "note_id": "01NOTE000000000000000001", "title": "Passport" }),
        );
        assert_eq!(renamed.summary(), "Rename a note to: Passport");
        assert_eq!(renamed.detail(), None, "the title is already the summary");
    }

    /// A revise card is the only place the old text is visible before it
    /// stops existing. Showing only the replacement would be asking for consent to
    /// a comparison the user cannot make.
    #[test]
    fn a_revise_card_shows_both_halves_of_the_change() {
        let p = proposal(
            "note.revise",
            serde_json::json!({
                "note_id": "01NOTE000000000000000001",
                "find": "Renewal is due in May.",
                "replace": "Renewal is due in June.",
            }),
        );
        assert_eq!(p.summary(), "Change text in an existing note");
        assert_eq!(
            p.detail().as_deref(),
            Some("Replacing:\nRenewal is due in May.\n\nWith:\nRenewal is due in June."),
        );
    }

    /// A revise with no `replace` is a deletion, and the card has to say so —
    /// "Replacing … With:" followed by nothing reads as a rendering bug.
    #[test]
    fn a_revise_card_names_a_deletion_as_one() {
        let p = proposal(
            "note.revise",
            serde_json::json!({
                "note_id": "01NOTE000000000000000001",
                "find": "The old plan is fine.",
            }),
        );
        assert_eq!(
            p.detail().as_deref(),
            Some("Deleting:\nThe old plan is fine.")
        );
    }

    /// The count is the scope of consent, since there is no partial approval. The last case pins
    /// the singular wording for pre-batching cards ([`AssistantProposal::batch_size`]).
    #[test]
    fn a_batch_card_says_how_many_it_would_tick() {
        let many = proposal(
            "routine.complete",
            serde_json::json!({
                "item_ids": ["i1", "i2", "i3"],
                "group_id": "g1",
                "date": "2026-08-14",
            }),
        );
        assert_eq!(many.summary(), "Mark 3 routine items done on 2026-08-14");

        let skipped = proposal(
            "routine.skip",
            serde_json::json!({
                "item_ids": ["i1", "i2"],
                "group_id": "g1",
                "date": "2026-08-14",
                "reason": "Travelling.",
            }),
        );
        assert_eq!(
            skipped.summary(),
            "Mark 2 routine items skipped on 2026-08-14"
        );
        assert_eq!(
            skipped.detail().as_deref(),
            Some("Reason given: Travelling."),
            "one reason covers the batch"
        );

        let old_shape = proposal(
            "routine.complete",
            serde_json::json!({ "item_id": "i1", "group_id": "g1", "date": "2026-08-14" }),
        );
        assert_eq!(
            old_shape.summary(),
            "Mark a routine item done on 2026-08-14",
            "a proposal stored before batching still reads correctly"
        );
    }

    /// The case worth catching: an action whose whole argument is what it
    /// read, proposed having read nothing. The card has to be able to say so,
    /// which means distinguishing "cites nothing" from "does not cite".
    #[test]
    fn an_action_that_should_cite_is_distinguishable_from_one_that_never_does() {
        let bare = proposal(
            "routine.complete",
            serde_json::json!({ "item_ids": ["i1"], "group_id": "g1", "date": "2026-08-14" }),
        );
        assert!(bare.cites_evidence(), "a completion always owes evidence");
        assert!(bare.evidence().is_empty());

        let note = proposal(
            "note.create",
            serde_json::json!({ "title": "t", "body": "b" }),
        );
        assert!(!note.cites_evidence(), "a note stands on its own wording");
        assert!(note.evidence().is_empty());
    }

    /// Any decision at all takes it out of the inbox — including one this build
    /// cannot name, which the projection and `core` both treat as terminal.
    #[test]
    fn any_decision_value_means_it_is_no_longer_waiting() {
        let mut p = proposal("note.create", serde_json::json!({ "title": "t" }));
        assert!(p.is_pending());
        p.decision = Some("superseded-by-a-later-build".into());
        assert!(!p.is_pending());
    }
}

#[cfg(test)]
mod feature_tests {
    use super::*;

    fn entry(key: &str, on: bool) -> ConfigEntry {
        ConfigEntry {
            key: key.to_string(),
            label: key.to_string(),
            group: ConfigGroup::Features,
            effective: ConfigValue::Bool(on),
            layer: ConfigLayer::Global,
            global: Some(ConfigValue::Bool(on)),
            device: None,
            default: ConfigValue::Bool(true),
            applies_immediately: false,
            choices: None,
            int_range: None,
        }
    }

    /// The wire names must match core's, or a feature reads as absent — which
    /// falls back to *on*, so the mismatch is silent rather than loud.
    #[test]
    fn keys_match_the_wire_names_core_publishes() {
        let expected = [
            "feature.journal",
            "feature.notes",
            "feature.routines",
            "feature.finances",
            "feature.auto_import",
            "feature.llm",
            "feature.documents",
            "feature.tasks",
            "feature.planning",
            "feature.people",
        ];
        let actual: Vec<&str> = ALL_FEATURES.iter().map(|f| f.key()).collect();
        assert_eq!(actual, expected);
    }

    /// An empty or partial response must read as everything on. The opposite
    /// default would blank the whole app on a failed read, which looks like data
    /// loss rather than a preference.
    #[test]
    fn a_missing_key_reads_as_on() {
        assert_eq!(Features::from_entries(&[]), Features::default());

        let partial = Features::from_entries(&[entry("feature.finances", false)]);
        assert!(!partial.on(Feature::Finances));
        assert!(
            partial.on(Feature::Journal),
            "an absent key must read as on"
        );
    }

    /// A value of the wrong type is a bug in the writer; reading it as "off"
    /// would hide a tab over it. Mirrors `ResolvedConfig::bool_of`.
    #[test]
    fn a_wrong_typed_value_reads_as_on() {
        let mut e = entry("feature.routines", false);
        e.effective = ConfigValue::Text("nope".into());
        assert!(Features::from_entries(&[e]).on(Feature::Routines));
    }

    #[test]
    fn any_is_true_when_one_owner_is_on() {
        let f = Features::from_entries(&[entry("feature.journal", false)]);
        assert!(f.any(&[Feature::Journal, Feature::Notes]));

        let neither = Features::from_entries(&[
            entry("feature.journal", false),
            entry("feature.notes", false),
        ]);
        assert!(!neither.any(&[Feature::Journal, Feature::Notes]));
    }
}

#[cfg(test)]
mod purge_display_tests {
    use super::*;

    /// The purge confirm is the last thing read before something irreversible.
    /// "Purge 1 documents" reads as a screen nobody proofread.
    #[test]
    fn counts_read_as_english() {
        assert_eq!(plural(1, "document"), "document");
        assert_eq!(plural(0, "document"), "documents");
        assert_eq!(plural(412, "document"), "documents");
    }

    /// `0` is "nothing", not "0 B". A group whose files are all shared frees
    /// nothing, and that is a sentence rather than a quantity.
    #[test]
    fn bytes_read_as_english() {
        assert_eq!(human_bytes(0), "nothing");
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(18_402), "18 KB");
        assert_eq!(human_bytes(31 * 1024 * 1024), "31.0 MB");
    }

    #[test]
    fn a_timestamp_renders_as_its_date() {
        assert_eq!(day_of("2026-02-01T09:00:00Z"), "2026-02-01");
        // Lenient: an unexpected shape still renders something.
        assert_eq!(day_of("2026-02-01"), "2026-02-01");
        assert_eq!(day_of(""), "");
    }

    /// A group larger than one preview page must be reported as truncated, or
    /// the confirm implies it covered rows the user never saw.
    #[test]
    fn a_group_bigger_than_its_page_reports_itself_truncated() {
        let mut p = PurgePreview {
            group: "newsletter".into(),
            items: vec![],
            total: 412,
            bytes_reclaimable: 0,
            bytes_shared: 0,
            token: "t".into(),
            listed: 200,
        };
        assert!(p.is_truncated());
        p.total = 200;
        assert!(!p.is_truncated());
    }
}

#[cfg(test)]
mod reply_outcome_tests {
    use super::*;

    fn proposal(decision: Option<&str>) -> AssistantProposal {
        AssistantProposal {
            proposal_id: "p".into(),
            thread_id: "t".into(),
            message_id: "m".into(),
            action: "note.create".into(),
            args: serde_json::json!({}),
            rationale: String::new(),
            reversible: true,
            created_at: String::new(),
            decision: decision.map(str::to_string),
        }
    }

    /// The case that motivated it: prose claiming four actions, no suggestions.
    #[test]
    fn a_reply_with_no_suggestions_says_nothing_changed() {
        assert_eq!(reply_outcome(&[]), "No changes made in this reply.");
    }

    #[test]
    fn granted_waiting_and_declined_are_counted_apart() {
        let ps = [
            proposal(Some("approved")),
            proposal(Some("approved")),
            proposal(None),
            proposal(Some("rejected")),
        ];
        assert_eq!(
            reply_outcome(&ps),
            "Carried out: 2 · Waiting for you: 1 · Declined: 1"
        );
    }
}

/// The frontend's half of `fixtures/view_agreement.json` (review T10). Core serialises each view
/// to that file; these mirrors must read it back unchanged. A field renamed on one side comes
/// back as its default here, which no longer matches.
#[cfg(test)]
mod view_agreement_tests {
    use super::*;
    use serde::de::DeserializeOwned;

    fn round_trips<T: DeserializeOwned + Serialize>(key: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/view_agreement.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let all: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let section = all[key].clone();
        assert!(section.is_object(), "the fixture has no `{key}`");
        let read: T = serde_json::from_value(section.clone())
            .unwrap_or_else(|e| panic!("`{key}` does not decode: {e}"));
        assert_eq!(serde_json::to_value(&read).unwrap(), section, "`{key}`");
    }

    #[test]
    fn the_plan_and_people_mirrors_read_every_field_core_writes() {
        round_trips::<PlanCard>("plan_card");
        round_trips::<TodayView>("today");
        round_trips::<PersonView>("person");
        round_trips::<QuestionCard>("question_card");
    }
}
