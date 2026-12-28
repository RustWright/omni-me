use async_trait::async_trait;
use surrealdb::types::SurrealValue;

use crate::db::Database;

use super::lww;
use super::projection::{Projection, SearchIndex};
use super::record_type_projection::journal_record_type;
use super::store::{Event, EventError};

/// Projection that maintains two read tables:
/// - `journal_entries` keyed by `date` (one per day), with `journal_id` for sync routing
/// - `generic_notes`   keyed by `note_id` (ULID), with user-supplied `title`
pub struct NotesProjection;

// "Day complete" is whatever the record type declares required, read per event, never cached:
// `RecordTypeProjection` runs first, so a replay sees each declaration as of its event and
// reconstructs history rather than reinterpreting it.

impl NotesProjection {
    pub const NAME: &'static str = "notes";
}

#[async_trait]
impl Projection for NotesProjection {
    fn name(&self) -> &str {
        Self::NAME
    }

    // 4: body, title, closed and derived fields fold by edit time (ruling 140).
    fn version(&self) -> u32 {
        4
    }

    async fn init_schema(&self, db: &Database) -> Result<(), EventError> {
        db.query(
            "DEFINE TABLE IF NOT EXISTS journal_entries SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS journal_id ON journal_entries TYPE string;
             DEFINE FIELD IF NOT EXISTS date ON journal_entries TYPE string;
             DEFINE FIELD IF NOT EXISTS raw_text ON journal_entries TYPE string;
             DEFINE FIELD IF NOT EXISTS tags ON journal_entries TYPE array;
             DEFINE FIELD IF NOT EXISTS tags.* ON journal_entries TYPE string;
             DEFINE FIELD IF NOT EXISTS summary ON journal_entries TYPE option<string>;
             DEFINE FIELD IF NOT EXISTS closed ON journal_entries TYPE bool;
             DEFINE FIELD IF NOT EXISTS complete ON journal_entries TYPE bool;
             DEFINE FIELD IF NOT EXISTS legacy_properties ON journal_entries TYPE option<object> FLEXIBLE;
             DEFINE FIELD IF NOT EXISTS created_at ON journal_entries TYPE datetime;
             DEFINE FIELD IF NOT EXISTS updated_at ON journal_entries TYPE datetime;
             DEFINE INDEX IF NOT EXISTS idx_journal_id ON journal_entries FIELDS journal_id UNIQUE;

             DEFINE TABLE IF NOT EXISTS generic_notes SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS title ON generic_notes TYPE string;
             DEFINE FIELD IF NOT EXISTS raw_text ON generic_notes TYPE string;
             DEFINE FIELD IF NOT EXISTS tags ON generic_notes TYPE array;
             DEFINE FIELD IF NOT EXISTS tags.* ON generic_notes TYPE string;
             DEFINE FIELD IF NOT EXISTS summary ON generic_notes TYPE option<string>;
             DEFINE FIELD IF NOT EXISTS legacy_properties ON generic_notes TYPE option<object> FLEXIBLE;
             DEFINE FIELD IF NOT EXISTS created_at ON generic_notes TYPE datetime;
             DEFINE FIELD IF NOT EXISTS updated_at ON generic_notes TYPE datetime;
             -- ⚠️ Bookkeeping, not content: the ids of the append events already
             -- folded into `raw_text`. Every other arm here overwrites and is
             -- replay-safe for free; concatenation is not, and `catch_up` can
             -- re-apply into a live table when a projection's watermark regresses
             -- (re-enabling the Notes feature does exactly that). ⛔ Never expose
             -- this to the UI or the search index — it is how the fold converges,
             -- not something the user wrote.
             --
             -- ⛔ **Nor to the assistant**, and that one needs a second place:
             -- `store::read` selects `*`, so the column reached the model until it
             -- was listed in `CatalogEntry::hidden_fields` for `note`. Any
             -- bookkeeping column added here must be added there too — nothing
             -- connects them but this comment.
             --
             -- ⚠️ `option<` is load-bearing, unlike `tags` beside it. A writer must
             -- decide a note's tags; no writer but `on_generic_appended` should
             -- ever have to know this column exists, and SCHEMAFULL would reject
             -- every row that left it out. Absent reads as nothing-folded-yet,
             -- which is exactly right — and it is why the other arms can leave it
             -- alone and still preserve it.
             DEFINE FIELD IF NOT EXISTS applied_appends ON generic_notes TYPE option<array>;
             DEFINE FIELD IF NOT EXISTS applied_appends.* ON generic_notes TYPE string;",
        )
        .await?.check()?;
        db.query(lww::STAMPS_SCHEMA).await?.check()?;

        Ok(())
    }

    // One index per field: a full-text index covers exactly one field, so a note's
    // title and body are two indexes and a query ORs them.
    fn search_indexes(&self) -> &'static [SearchIndex] {
        &[
            SearchIndex {
                table: "journal_entries",
                name: "idx_journal_raw_text_fts",
                field: "raw_text",
                ledger: false,
            },
            SearchIndex {
                table: "generic_notes",
                name: "idx_note_title_fts",
                field: "title",
                ledger: false,
            },
            SearchIndex {
                table: "generic_notes",
                name: "idx_note_raw_text_fts",
                field: "raw_text",
                ledger: false,
            },
        ]
    }

    async fn clear_tables(&self, db: &Database) -> Result<(), EventError> {
        db.query(
            "DELETE FROM journal_entries;
             DELETE FROM generic_notes;",
        )
        .await?
        .check()?;
        lww::clear_stamps(db, &["journal_entries", "generic_notes"]).await
    }

    async fn apply(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        match event.event_type.as_str() {
            "journal_entry_created" => self.on_journal_created(event, db).await,
            "journal_entry_updated" => self.on_journal_updated(event, db).await,
            "journal_entry_closed" => self.on_journal_closed(event, db, true).await,
            "journal_entry_reopened" => self.on_journal_closed(event, db, false).await,
            "generic_note_created" => self.on_generic_created(event, db).await,
            "generic_note_updated" => self.on_generic_updated(event, db).await,
            "generic_note_renamed" => self.on_generic_renamed(event, db).await,
            "generic_note_appended" => self.on_generic_appended(event, db).await,
            "note_llm_processed" => self.on_llm_processed(event, db).await,
            _ => Ok(()),
        }
    }
}

impl NotesProjection {
    /// Every journal write: the row exists after it, with defaults only where nothing was held,
    /// then `guarded` sets the fields this event carries if it is the latest edit of them.
    /// UPSERT keyed on the date, so two devices' creates converge and a rebuild is idempotent.
    async fn write_journal(
        &self,
        event: &Event,
        db: &Database,
        legacy_properties: Option<serde_json::Value>,
        field: &str,
        set: &str,
        bind: impl FnOnce(lww::Query<'_>) -> lww::Query<'_>,
    ) -> Result<(), EventError> {
        let date = event.aggregate_id.clone();
        let sql = lww::transaction(&[
            format!(
                "UPSERT type::record('journal_entries', $date) SET
                    journal_id = $date,
                    date = $date,
                    raw_text = raw_text ?? '',
                    complete = complete ?? false,
                    tags = tags ?? [],
                    summary = summary ?? NONE,
                    closed = closed ?? false,
                    legacy_properties = $legacy_properties ?? legacy_properties ?? NONE,
                    {},
                    {};",
                lww::KEEP_EARLIEST_CREATED_AT,
                lww::TOUCH_UPDATED_AT
            ),
            lww::guarded(
                "journal_entries",
                "stamp",
                "key",
                &format!("UPDATE type::record('journal_entries', $date) SET {set}"),
            ),
        ]);
        let q = db
            .query(sql)
            .bind(("stamp", lww::stamp_id("journal_entries", &date, field)))
            .bind(("key", lww::edit_key(event)))
            .bind(("date", date))
            .bind(("legacy_properties", legacy_properties))
            .bind(("ts", event.timestamp.to_rfc3339()));
        bind(q).await?.check()?;
        Ok(())
    }

    async fn on_journal_created(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        let legacy_properties = event.payload.get("legacy_properties").cloned();
        self.on_journal_body(event, db, legacy_properties).await
    }

    async fn on_journal_updated(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        self.on_journal_body(event, db, None).await
    }

    /// A create or an autosave: both carry the whole body.
    async fn on_journal_body(
        &self,
        event: &Event,
        db: &Database,
        legacy_properties: Option<serde_json::Value>,
    ) -> Result<(), EventError> {
        let raw_text = event.payload["raw_text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let record_type = journal_record_type(db).await;
        let complete = is_complete(&raw_text, &record_type.required_keys());
        self.write_journal(
            event,
            db,
            legacy_properties,
            "raw_text",
            "raw_text = $raw_text, complete = $complete",
            |q| q.bind(("raw_text", raw_text)).bind(("complete", complete)),
        )
        .await
    }

    async fn on_journal_closed(
        &self,
        event: &Event,
        db: &Database,
        closed: bool,
    ) -> Result<(), EventError> {
        self.write_journal(event, db, None, "closed", "closed = $closed", |q| {
            q.bind(("closed", closed))
        })
        .await
    }

    /// Every generic-note write, shaped as [`Self::write_journal`]: `sets` are `(field, SET
    /// clause)` pairs, each guarded by its own field's stamp.
    async fn write_note(
        &self,
        event: &Event,
        db: &Database,
        legacy_properties: Option<serde_json::Value>,
        sets: &[(&str, &str)],
        bind: impl FnOnce(lww::Query<'_>) -> lww::Query<'_>,
    ) -> Result<(), EventError> {
        let note_id = event.aggregate_id.clone();
        let mut statements = vec![format!(
            "UPSERT type::record('generic_notes', $note_id) SET
                title = title ?? '',
                raw_text = raw_text ?? '',
                tags = tags ?? [],
                summary = summary ?? NONE,
                legacy_properties = $legacy_properties ?? legacy_properties ?? NONE,
                {},
                {};",
            lww::KEEP_EARLIEST_CREATED_AT,
            lww::TOUCH_UPDATED_AT
        )];
        for (i, (_, set)) in sets.iter().enumerate() {
            statements.push(lww::guarded(
                "generic_notes",
                &format!("stamp_{i}"),
                "key",
                &format!("UPDATE type::record('generic_notes', $note_id) SET {set}"),
            ));
        }
        let mut q = db
            .query(lww::transaction(&statements))
            .bind(("key", lww::edit_key(event)))
            .bind(("legacy_properties", legacy_properties))
            .bind(("ts", event.timestamp.to_rfc3339()));
        for (i, (field, _)) in sets.iter().enumerate() {
            q = q.bind((
                format!("stamp_{i}"),
                lww::stamp_id("generic_notes", &note_id, field),
            ));
        }
        bind(q.bind(("note_id", note_id))).await?.check()?;
        Ok(())
    }

    async fn on_generic_created(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        let title = event.payload["title"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let raw_text = event.payload["raw_text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let legacy_properties = event.payload.get("legacy_properties").cloned();
        self.write_note(
            event,
            db,
            legacy_properties,
            &[
                ("title", "title = $title"),
                ("raw_text", "raw_text = $raw_text"),
            ],
            |q| q.bind(("title", title)).bind(("raw_text", raw_text)),
        )
        .await
    }

    async fn on_generic_updated(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        let raw_text = event.payload["raw_text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        self.write_note(
            event,
            db,
            None,
            &[("raw_text", "raw_text = $raw_text")],
            |q| q.bind(("raw_text", raw_text)),
        )
        .await
    }

    async fn on_generic_renamed(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        let title = event.payload["title"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        self.write_note(event, db, None, &[("title", "title = $title")], |q| {
            q.bind(("title", title))
        })
        .await
    }

    /// Add text to the end of a note's body without restating the rest of it.
    ///
    /// An edit of the body like any other, so one older than the body's last whole edit is
    /// dropped (ruling 140: no merge). Replay re-applies with an equal key, so the row also
    /// records applied event ids: concatenation is the one fold that is not idempotent.
    async fn on_generic_appended(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        let added = event.payload["added_text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        // SET applies in order, so `applied_appends` must come after the clause reading it.
        // The separator is bound, never inlined, to avoid escaping questions.
        self.write_note(
            event,
            db,
            None,
            &[(
                "raw_text",
                "raw_text = IF $eid IN (applied_appends ?? []) { raw_text }
                            ELSE IF raw_text = '' { $added }
                            ELSE { raw_text + $sep + $added },
                 applied_appends = array::union(applied_appends ?? [], [$eid])",
            )],
            |q| {
                q.bind(("eid", event.id.clone()))
                    .bind(("added", added))
                    .bind(("sep", "\n\n"))
            },
        )
        .await
    }

    async fn on_llm_processed(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        let aggregate_id = event.payload["aggregate_id"]
            .as_str()
            .unwrap_or(&event.aggregate_id)
            .to_string();
        let derived = &event.payload["derived"];
        let tags: Vec<String> = derived["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let summary = derived["summary"].as_str().map(String::from);
        let ts = event.timestamp.to_rfc3339();

        // aggregate_id is either a journal date or a generic-note ULID; exactly one row exists.
        // Non-creating, so an llm event for a note never spawns a phantom journal row.
        let mut statements = Vec::new();
        for (table, stamp) in [
            ("journal_entries", "journal_stamp"),
            ("generic_notes", "note_stamp"),
        ] {
            let write = lww::guarded(
                table,
                stamp,
                "key",
                &format!(
                    "UPDATE type::record('{table}', $aggregate_id) SET
                        tags = $tags, summary = $summary, {}",
                    lww::TOUCH_UPDATED_AT
                ),
            );
            statements.push(format!(
                "IF record::exists(type::record('{table}', $aggregate_id)) {{ {write} }};"
            ));
        }
        db.query(lww::transaction(&statements))
            .bind((
                "journal_stamp",
                lww::stamp_id("journal_entries", &aggregate_id, "derived"),
            ))
            .bind((
                "note_stamp",
                lww::stamp_id("generic_notes", &aggregate_id, "derived"),
            ))
            .bind(("key", lww::edit_key(event)))
            .bind(("aggregate_id", aggregate_id))
            .bind(("tags", tags))
            .bind(("summary", summary))
            .bind(("ts", ts))
            .await?
            .check()?;

        Ok(())
    }
}

/// Complete when every required property of the record type has a non-empty frontmatter value.
/// Fails closed on an empty `required` list: vacuously complete would auto-close the whole
/// back catalogue read-only.
/// - Fenced frontmatter is scanned to the closing `---`, skipping blanks, continuations and
///   block-list items, so none can hide a later key.
/// - Without a fence, the leading run of `key: value` lines is read, stopping at the body.
/// - A duplicate key counts as filled if any occurrence is non-empty (unlike last-wins YAML).
fn is_complete(raw_text: &str, required: &[&str]) -> bool {
    if required.is_empty() {
        return false;
    }

    // Single-pass scan over `&str` slices — the only allocation is the found-set,
    // which is sized to the declaration rather than to a constant. We short-circuit
    // as soon as every required property is satisfied, so this stays cheap on every
    // keystroke-triggered auto-save.
    let mut found = vec![false; required.len()];

    let mut lines = raw_text.lines();

    // Peek the first non-blank line: a `---` there opens fenced frontmatter
    // (scanned to the closing fence). Anything else is the fence-less shape, so
    // that line is the first content line and must still be processed below.
    let mut fenced = false;
    let mut first_content: Option<&str> = None;
    for line in lines.by_ref() {
        if line.trim().is_empty() {
            continue;
        }
        if line.trim() == "---" {
            fenced = true;
        } else {
            first_content = Some(line);
        }
        break;
    }

    let mut seen_kv = false;
    for line in first_content.into_iter().chain(lines) {
        let trimmed = line.trim();

        if fenced && trimmed == "---" {
            break; // closing fence ends the frontmatter
        }
        if trimmed == "---" {
            continue; // a stray fence line in the fence-less shape
        }
        if trimmed.is_empty() {
            // A blank line never ends a fenced block; in the fence-less shape it
            // ends the frontmatter once we've consumed a kv (it's the body gap).
            if !fenced && seen_kv {
                break;
            }
            continue;
        }
        // Indented lines and block-list items are YAML continuations of the
        // preceding key — never a terminator, never a new key.
        if line.starts_with(char::is_whitespace) || trimmed.starts_with('-') {
            continue;
        }

        let Some((key, value)) = trimmed.split_once(':') else {
            // A non-kv line at column 0 is the body in the fence-less shape;
            // inside a fence we keep scanning to the closing `---`.
            if !fenced && seen_kv {
                break;
            }
            continue;
        };
        seen_kv = true;

        if value.trim().is_empty() {
            // Empty value can never satisfy a required property, but the line
            // still counts as a kv for the fence-less termination heuristic.
            continue;
        }
        let key = key.trim();
        for (i, required) in required.iter().enumerate() {
            if !found[i] && key.eq_ignore_ascii_case(required) {
                found[i] = true;
                break; // a single key matches at most one required entry
            }
        }
        if found.iter().all(|&b| b) {
            return true;
        }
    }

    found.iter().all(|&b| b)
}

/// Re-judge every journal entry's `complete` against `required`, after the journal's
/// declaration changed. Returns how many rows flipped.
/// `complete` is derived, so it carries no LWW stamp: the next body event recomputes it anyway.
pub(crate) async fn recompute_journal_completeness(
    db: &Database,
    required: &[&str],
) -> Result<usize, EventError> {
    #[derive(SurrealValue)]
    struct Row {
        id: String,
        raw_text: String,
        complete: bool,
    }

    let mut resp = db
        .query("SELECT meta::id(id) AS id, raw_text, complete FROM journal_entries")
        .await?;
    let rows: Vec<Row> = resp.take(0)?;

    let (mut now_complete, mut now_incomplete) = (Vec::new(), Vec::new());
    for row in rows {
        match (row.complete, is_complete(&row.raw_text, required)) {
            (false, true) => now_complete.push(row.id),
            (true, false) => now_incomplete.push(row.id),
            _ => {}
        }
    }

    for (ids, value) in [(&now_complete, true), (&now_incomplete, false)] {
        if ids.is_empty() {
            continue;
        }
        db.query("UPDATE journal_entries SET complete = $value WHERE meta::id(id) IN $ids")
            .bind(("value", value))
            .bind(("ids", ids.clone()))
            .await?
            .check()?;
    }
    Ok(now_complete.len() + now_incomplete.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::events::projection::ProjectionRunner;
    use crate::events::store::{EventStore, NewEvent, SurrealEventStore};
    use crate::record_type::RecordType;
    use chrono::Utc;

    /// The keys the journal used before record types existed, taken from the
    /// preset that actually ships rather than restated as literals.
    ///
    /// Every `is_complete_*` case below predates this phase and passes
    /// unchanged through it. That is the migration claim at unit level: if the
    /// generalized scanner and the reflective preset together disagree with the
    /// old hardcoded array on any of these shapes, one of these tests fails.
    fn reflective() -> RecordType {
        RecordType::journal_reflective()
    }

    #[test]
    fn is_complete_detects_all_three_properties() {
        let text = "---\nhomework_for_life: shipped event schema\ngrateful_for: coffee\nlearnt_today: surreal flexible types\n---\nBody goes here.";
        assert!(is_complete(text, &reflective().required_keys()));
    }

    #[test]
    fn is_complete_false_when_any_property_empty() {
        let text = "homework_for_life: shipped\ngrateful_for:\nlearnt_today: things";
        assert!(!is_complete(text, &reflective().required_keys()));
    }

    #[test]
    fn is_complete_false_when_property_missing() {
        let text = "homework_for_life: shipped\nlearnt_today: things";
        assert!(!is_complete(text, &reflective().required_keys()));
    }

    #[test]
    fn is_complete_accepts_no_fences() {
        // Common mobile-entry shape: no leading ---
        let text = "homework_for_life: a\ngrateful_for: b\nlearnt_today: c\n\nbody";
        assert!(is_complete(text, &reflective().required_keys()));
    }

    #[test]
    fn is_complete_recognizes_journal_template_when_filled() {
        // Cross-crate parity: this parser must accept a filled-in render of the frontend's
        // `journal_template`, or auto-close breaks. If you change `journal_template::render`,
        // update this fixture too.
        let filled = "---\n\
            date: 2026-04-25\n\
            tags: [daily_note]\n\
            homework_for_life: notice when assumptions diverge across crates\n\
            grateful_for: regression tests that lock invisible contracts\n\
            learnt_today: chrono encodes the entire calendar ruleset\n\
            ---\n\
            \n\
            ## What happened today? (Add as much detail as you want)\n\
            \n";
        assert!(
            is_complete(filled, &reflective().required_keys()),
            "filled-in journal template must register as complete"
        );
    }

    #[test]
    fn is_complete_accepts_block_list_tags() {
        // The bug this hardening targets: a `tags:` block list (empty scalar
        // value + indented `- item` lines) used to terminate the scan before
        // the reflection keys below it were seen. Obsidian imports write tags
        // this way by default.
        let text = "---\n\
            tags:\n\
            \x20 - daily_note\n\
            \x20 - work\n\
            homework_for_life: shipped the parser\n\
            grateful_for: block lists\n\
            learnt_today: fence-aware scanning\n\
            ---\n\
            body";
        assert!(
            is_complete(text, &reflective().required_keys()),
            "block-list tags must not hide the reflections"
        );
    }

    #[test]
    fn is_complete_accepts_reordered_keys() {
        // Reflections first, other keys (incl. a block list) after — the scan
        // must cover the whole fence regardless of order.
        let text = "---\n\
            learnt_today: order independence\n\
            grateful_for: coffee\n\
            homework_for_life: notice ordering assumptions\n\
            tags:\n\
            \x20 - daily_note\n\
            date: 2026-07-03\n\
            ---\n\
            body";
        assert!(
            is_complete(text, &reflective().required_keys()),
            "reordered keys must still register complete"
        );
    }

    #[test]
    fn is_complete_accepts_blank_lines_in_frontmatter() {
        // A stray blank line between properties used to end the scan after the
        // first kv. Inside a fence it must be skipped, not treated as the body.
        let text = "---\n\
            homework_for_life: a\n\
            \n\
            grateful_for: b\n\
            \n\
            learnt_today: c\n\
            ---";
        assert!(
            is_complete(text, &reflective().required_keys()),
            "blank lines inside the fence must not terminate the scan"
        );
    }

    #[test]
    fn is_complete_accepts_block_list_without_fence() {
        // Fence-less mobile shape can also carry a block list; indented
        // continuation lines still must not terminate the leading run.
        let text = "tags:\n\
            \x20 - daily_note\n\
            homework_for_life: a\n\
            grateful_for: b\n\
            learnt_today: c\n\
            \n\
            body";
        assert!(
            is_complete(text, &reflective().required_keys()),
            "fence-less block list must not hide the reflections"
        );
    }

    #[test]
    fn is_complete_is_false_when_no_properties_are_required() {
        // The vacuous-truth trap. `[].iter().all()` is `true`, so the obvious
        // generalization would mark EVERY entry complete the moment a record type
        // declares nothing required — and `complete` is what `auto_close` acts on,
        // so the whole back catalogue would close itself and go read-only. The
        // minimal preset is exactly that declaration, so this is not hypothetical.
        let filled = "---\nhomework_for_life: a\ngrateful_for: b\nlearnt_today: c\n---\nbody";
        assert!(
            !is_complete(filled, &[]),
            "nothing required must mean nothing to finish, not everything finished"
        );
        assert!(
            RecordType::journal_minimal().required_keys().is_empty(),
            "the minimal preset is what reaches the branch above"
        );
    }

    #[test]
    fn is_complete_follows_a_declaration_that_is_not_the_reflective_one() {
        // The point of the phase: the scanner has no opinion about which keys
        // matter. A fourth property participates, and a dropped one stops.
        let text = "---\nmood: 7\ngrateful_for: b\n---\nbody";
        assert!(is_complete(text, &["mood", "grateful_for"]));
        assert!(
            !is_complete(text, &["mood", "grateful_for", "learnt_today"]),
            "a declared-but-absent key must still block completeness"
        );
    }

    #[test]
    fn is_complete_false_for_body_prose_only() {
        // Regression: prose that merely contains a colon must not read as a
        // complete frontmatter. The first non-kv line ends the fence-less run.
        let text = "Meeting notes: discussed the roadmap\nAction items follow.\nMore body.";
        assert!(!is_complete(text, &reflective().required_keys()));
    }

    #[test]
    fn is_complete_false_when_block_list_property_is_a_reflection() {
        // A reflection expressed as a block list has an empty scalar value, so
        // it is *not* filled — the value lives on the indented items, which we
        // skip. This is fine: the property panel never emits reflections as
        // block lists, and a truly empty reflection should stay incomplete.
        let text = "---\n\
            homework_for_life:\n\
            \x20 - a\n\
            grateful_for: b\n\
            learnt_today: c\n\
            ---";
        assert!(!is_complete(text, &reflective().required_keys()));
    }

    #[tokio::test]
    async fn journal_created_projects_by_date() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        // aggregate_id IS the date under the current model.
        let event = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_created".into(),
                aggregate_id: "2026-04-19".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({
                    "journal_id": "2026-04-19",
                    "date": "2026-04-19",
                    "raw_text": "Opening entry."
                }),
            })
            .await
            .unwrap();

        runner.apply_events(&[event]).await.unwrap();

        let mut resp = db
            .query("SELECT * FROM type::record('journal_entries', '2026-04-19')")
            .await
            .unwrap();
        let raw_text: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(raw_text.as_deref(), Some("Opening entry."));
        let complete: Option<bool> = resp.take("complete").unwrap();
        assert_eq!(complete, Some(false));
        // journal_id mirrors the date (deterministic identity).
        let journal_id: Option<String> = resp.take("journal_id").unwrap();
        assert_eq!(journal_id.as_deref(), Some("2026-04-19"));
    }

    #[tokio::test]
    async fn journal_two_device_creates_converge_no_collision() {
        // The headline sync bug: two devices each "create" the same day. With
        // the date-keyed identity + UPSERT this converges on ONE row (no
        // duplicate-key error), and a cross-device edit lands on it.
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let created_a = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_created".into(),
                aggregate_id: "2026-04-19".into(),
                timestamp: Utc::now(),
                device_id: "device-a".into(),
                payload: serde_json::json!({ "journal_id": "2026-04-19", "date": "2026-04-19", "raw_text": "from A" }),
            })
            .await
            .unwrap();
        // Device B's create for the same day arrives (would be a CREATE collision
        // under the old code, aborting the whole pulled batch).
        let created_b = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_created".into(),
                aggregate_id: "2026-04-19".into(),
                timestamp: Utc::now(),
                device_id: "device-b".into(),
                payload: serde_json::json!({ "journal_id": "2026-04-19", "date": "2026-04-19", "raw_text": "from B" }),
            })
            .await
            .unwrap();
        // A body edit from device B routes by date and lands on the shared row.
        let updated_b = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_updated".into(),
                aggregate_id: "2026-04-19".into(),
                timestamp: Utc::now(),
                device_id: "device-b".into(),
                payload: serde_json::json!({ "journal_id": "2026-04-19", "raw_text": "merged body" }),
            })
            .await
            .unwrap();

        // Best-effort apply reports ZERO failures — no collision.
        let failed = runner
            .apply_events_resilient(&[created_a, created_b, updated_b])
            .await;
        assert_eq!(
            failed, 0,
            "no duplicate-key error across two devices' creates"
        );

        // Exactly one row for the day, carrying the cross-device edit.
        let mut resp = db
            .query("SELECT count() AS n FROM journal_entries GROUP ALL")
            .await
            .unwrap();
        let n: Option<i64> = resp.take("n").unwrap();
        assert_eq!(n, Some(1), "one converged row per day");

        let mut resp = db
            .query("SELECT raw_text FROM type::record('journal_entries', '2026-04-19')")
            .await
            .unwrap();
        let raw: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(
            raw.as_deref(),
            Some("merged body"),
            "cross-device edit lands"
        );
    }

    #[tokio::test]
    async fn journal_update_materializes_row_when_create_missing() {
        // The "content edits don't materialize on sync" bug: an update whose
        // create this device never saw must still produce a visible entry.
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let update_only = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_updated".into(),
                aggregate_id: "2026-05-01".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({ "journal_id": "2026-05-01", "raw_text": "orphan edit" }),
            })
            .await
            .unwrap();

        runner.apply_events(&[update_only]).await.unwrap();

        let mut resp = db
            .query(
                "SELECT raw_text, date, closed FROM type::record('journal_entries', '2026-05-01')",
            )
            .await
            .unwrap();
        let raw: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(
            raw.as_deref(),
            Some("orphan edit"),
            "update upserts a full valid row"
        );
        let date: Option<String> = resp.take("date").unwrap();
        assert_eq!(
            date.as_deref(),
            Some("2026-05-01"),
            "date backfilled from aggregate_id"
        );
        let closed: Option<bool> = resp.take("closed").unwrap();
        assert_eq!(closed, Some(false), "required fields defaulted");
    }

    #[tokio::test]
    async fn journal_updated_recomputes_complete() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let e1 = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_created".into(),
                aggregate_id: "2026-04-19".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({
                    "journal_id": "2026-04-19",
                    "date": "2026-04-19",
                    "raw_text": "empty"
                }),
            })
            .await
            .unwrap();

        let e2 = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_updated".into(),
                aggregate_id: "2026-04-19".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({
                    "journal_id": "2026-04-19",
                    "raw_text": "homework_for_life: a\ngrateful_for: b\nlearnt_today: c"
                }),
            })
            .await
            .unwrap();

        runner.apply_events(&[e1, e2]).await.unwrap();

        let mut resp = db
            .query("SELECT * FROM type::record('journal_entries', '2026-04-19')")
            .await
            .unwrap();
        let complete: Option<bool> = resp.take("complete").unwrap();
        assert_eq!(
            complete,
            Some(true),
            "complete flips to true once 3 properties are filled"
        );
    }

    #[tokio::test]
    async fn journal_closed_then_reopened() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let jid = "2026-04-19"; // aggregate_id == date
        let e1 = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_created".into(),
                aggregate_id: jid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({
                    "journal_id": jid,
                    "date": "2026-04-19",
                    "raw_text": "x"
                }),
            })
            .await
            .unwrap();

        let e2 = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_closed".into(),
                aggregate_id: jid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({ "journal_id": jid, "trigger": "manual" }),
            })
            .await
            .unwrap();

        let e3 = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_reopened".into(),
                aggregate_id: jid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({ "journal_id": jid }),
            })
            .await
            .unwrap();

        runner.apply_events(&[e1, e2, e3]).await.unwrap();

        let mut resp = db
            .query("SELECT closed FROM type::record('journal_entries', '2026-04-19')")
            .await
            .unwrap();
        let closed: Option<bool> = resp.take("closed").unwrap();
        assert_eq!(closed, Some(false));
    }

    #[tokio::test]
    async fn generic_note_lifecycle() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let nid = "01JKNOTE00000000000000000A";
        let events = [
            (
                "generic_note_created",
                serde_json::json!({
                    "note_id": nid, "title": "Ideas", "raw_text": "first"
                }),
            ),
            (
                "generic_note_updated",
                serde_json::json!({
                    "note_id": nid, "raw_text": "second"
                }),
            ),
            (
                "generic_note_renamed",
                serde_json::json!({
                    "note_id": nid, "title": "Renamed"
                }),
            ),
        ];

        for (et, payload) in events {
            let e = store
                .append(NewEvent {
                    id: None,
                    event_type: et.into(),
                    aggregate_id: nid.into(),
                    timestamp: Utc::now(),
                    device_id: "d1".into(),
                    payload,
                })
                .await
                .unwrap();
            runner.apply_events(&[e]).await.unwrap();
        }

        let mut resp = db
            .query("SELECT * FROM type::record('generic_notes', '01JKNOTE00000000000000000A')")
            .await
            .unwrap();
        let title: Option<String> = resp.take("title").unwrap();
        assert_eq!(title.as_deref(), Some("Renamed"));
        let raw: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(raw.as_deref(), Some("second"));
    }

    /// Appending adds to the body and leaves what was there, separated by a
    /// blank line — and an append to an empty note does not lead with one.
    #[tokio::test]
    async fn appending_adds_to_the_body_without_replacing_it() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let nid = "01JKNOTE00000000000000000B";
        for (et, payload) in [
            (
                "generic_note_created",
                serde_json::json!({ "note_id": nid, "title": "Trip", "raw_text": "Book flights." }),
            ),
            (
                "generic_note_appended",
                serde_json::json!({ "note_id": nid, "added_text": "Booked, 3rd of May." }),
            ),
        ] {
            let e = store
                .append(NewEvent {
                    id: None,
                    event_type: et.into(),
                    aggregate_id: nid.into(),
                    timestamp: Utc::now(),
                    device_id: "d1".into(),
                    payload,
                })
                .await
                .unwrap();
            runner.apply_events(&[e]).await.unwrap();
        }

        let mut resp = db
            .query("SELECT * FROM type::record('generic_notes', '01JKNOTE00000000000000000B')")
            .await
            .unwrap();
        let raw: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(
            raw.as_deref(),
            Some("Book flights.\n\nBooked, 3rd of May."),
            "the original body must survive, with the addition after a blank line"
        );
        let title: Option<String> = resp.take("title").unwrap();
        assert_eq!(title.as_deref(), Some("Trip"), "an append is not a rename");
    }

    /// The test this whole design exists for. Every other arm here
    /// overwrites, so replay is free; concatenation replayed is text duplicated.
    /// `rebuild()` clears first, but `catch_up()` re-applies into a live table
    /// whenever the minimum watermark regresses — which is what re-enabling the
    /// Notes feature does — so this is a real path, not a hypothetical one.
    #[tokio::test]
    async fn replaying_an_append_does_not_add_the_text_twice() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let nid = "01JKNOTE00000000000000000C";
        let created = store
            .append(NewEvent {
                id: None,
                event_type: "generic_note_created".into(),
                aggregate_id: nid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({
                    "note_id": nid, "title": "Trip", "raw_text": "Book flights."
                }),
            })
            .await
            .unwrap();
        runner.apply_events(&[created]).await.unwrap();

        let appended = store
            .append(NewEvent {
                id: None,
                event_type: "generic_note_appended".into(),
                aggregate_id: nid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({ "note_id": nid, "added_text": "Booked." }),
            })
            .await
            .unwrap();

        // The same event, three times — once live and twice as catch-up would.
        for _ in 0..3 {
            runner
                .apply_events(std::slice::from_ref(&appended))
                .await
                .unwrap();
        }

        let mut resp = db
            .query("SELECT * FROM type::record('generic_notes', '01JKNOTE00000000000000000C')")
            .await
            .unwrap();
        let raw: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(
            raw.as_deref(),
            Some("Book flights.\n\nBooked."),
            "replay must not change the answer"
        );
    }

    /// Two different appends both land, in order — the dedup key is the event,
    /// not the text, so identical wording added twice on purpose is kept twice.
    #[tokio::test]
    async fn two_appends_both_land_even_with_the_same_words() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let nid = "01JKNOTE00000000000000000D";
        let created = store
            .append(NewEvent {
                id: None,
                event_type: "generic_note_created".into(),
                aggregate_id: nid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({ "note_id": nid, "title": "Log", "raw_text": "" }),
            })
            .await
            .unwrap();
        runner.apply_events(&[created]).await.unwrap();

        for _ in 0..2 {
            let e = store
                .append(NewEvent {
                    id: None,
                    event_type: "generic_note_appended".into(),
                    aggregate_id: nid.into(),
                    timestamp: Utc::now(),
                    device_id: "d1".into(),
                    payload: serde_json::json!({ "note_id": nid, "added_text": "ran" }),
                })
                .await
                .unwrap();
            runner.apply_events(&[e]).await.unwrap();
        }

        let mut resp = db
            .query("SELECT * FROM type::record('generic_notes', '01JKNOTE00000000000000000D')")
            .await
            .unwrap();
        let raw: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(
            raw.as_deref(),
            Some("ran\n\nran"),
            "an append to an empty body must not lead with a blank line, and two \
             distinct events are two additions"
        );
    }

    /// An append that arrives before the create it belongs to still materializes
    /// the row — the same "content edits don't materialize on sync" guarantee
    /// `on_generic_updated` carries, which an append must not quietly drop.
    #[tokio::test]
    async fn an_append_arriving_before_its_create_still_materializes_the_note() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let nid = "01JKNOTE00000000000000000E";
        let e = store
            .append(NewEvent {
                id: None,
                event_type: "generic_note_appended".into(),
                aggregate_id: nid.into(),
                timestamp: Utc::now(),
                device_id: "d2".into(),
                payload: serde_json::json!({ "note_id": nid, "added_text": "orphan line" }),
            })
            .await
            .unwrap();
        runner.apply_events(&[e]).await.unwrap();

        let mut resp = db
            .query("SELECT * FROM type::record('generic_notes', '01JKNOTE00000000000000000E')")
            .await
            .unwrap();
        let raw: Option<String> = resp.take("raw_text").unwrap();
        assert_eq!(raw.as_deref(), Some("orphan line"));
        let title: Option<String> = resp.take("title").unwrap();
        assert_eq!(title.as_deref(), Some(""), "SCHEMAFULL title is backfilled");
    }

    #[tokio::test]
    async fn llm_processed_routes_to_journal_by_date() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(NotesProjection)]);
        runner.init_all().await.unwrap();

        let jid = "2026-04-19"; // journal aggregate_id == date; llm routes by it
        let e1 = store
            .append(NewEvent {
                id: None,
                event_type: "journal_entry_created".into(),
                aggregate_id: jid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({
                    "journal_id": jid, "date": "2026-04-19", "raw_text": "body"
                }),
            })
            .await
            .unwrap();

        let e2 = store
            .append(NewEvent {
                id: None,
                event_type: "note_llm_processed".into(),
                aggregate_id: jid.into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({
                    "aggregate_id": jid,
                    "prompt_version": "v1",
                    "model": "gemini-flash",
                    "derived": { "tags": ["focus"], "summary": "productive day" }
                }),
            })
            .await
            .unwrap();

        runner.apply_events(&[e1, e2]).await.unwrap();

        let mut resp = db
            .query("SELECT summary FROM type::record('journal_entries', '2026-04-19')")
            .await
            .unwrap();
        let summary: Option<String> = resp.take("summary").unwrap();
        assert_eq!(summary.as_deref(), Some("productive day"));
    }
}
