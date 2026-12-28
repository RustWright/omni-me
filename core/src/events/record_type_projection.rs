//! Materializes `RecordTypeDeclared` into the `record_types` table.
//!
//! Modelled on `config_projection` down to the ordering guard, and for the same
//! reason: a declaration nobody revisits never self-corrects the way a note does.
//! Unlike config, it is read at point of use rather than once at startup, so a
//! shape changed on another device applies as soon as it syncs.

use async_trait::async_trait;

use crate::db::Database;
use crate::record_type::RecordType;

use super::notes_projection::recompute_journal_completeness;
use super::projection::Projection;
use super::store::{Event, EventError};
use super::types::RecordTypeDeclaredPayload;

pub struct RecordTypeProjection;

impl RecordTypeProjection {
    pub const NAME: &'static str = "record_types";
}

#[async_trait]
impl Projection for RecordTypeProjection {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn version(&self) -> u32 {
        // 2: a declaration re-judges journal completeness; the replay heals stale flags.
        2
    }

    async fn init_schema(&self, db: &Database) -> Result<(), EventError> {
        // Called twice on a normal boot, like `app_config` — once from the startup
        // read that needs a table to select from, once from `init_all`.
        db.query(
            "DEFINE TABLE IF NOT EXISTS record_types SCHEMAFULL;
             DEFINE FIELD IF NOT EXISTS name ON record_types TYPE string;
             DEFINE FIELD IF NOT EXISTS declaration ON record_types TYPE object FLEXIBLE;
             DEFINE FIELD IF NOT EXISTS updated_at ON record_types TYPE datetime;",
        )
        .await?
        .check()?;
        Ok(())
    }

    async fn clear_tables(&self, db: &Database) -> Result<(), EventError> {
        db.query("DELETE FROM record_types").await?.check()?;
        Ok(())
    }

    async fn apply(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        match event.event_type.as_str() {
            "record_type_declared" => self.on_declared(event, db).await,
            _ => Ok(()),
        }
    }
}

impl RecordTypeProjection {
    async fn on_declared(&self, event: &Event, db: &Database) -> Result<(), EventError> {
        // Skip, never error — `config_projection::on_set`'s reasoning applies
        // unchanged. A declaration this build cannot read came from a different
        // build, and failing the batch would take the user's unrelated edits down
        // with it to protect a shape.
        let parsed: RecordTypeDeclaredPayload = match serde_json::from_value(event.payload.clone())
        {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    event_id = %event.id,
                    aggregate_id = %event.aggregate_id,
                    error = %e,
                    "skipping a record type declaration this build cannot read"
                );
                return Ok(());
            }
        };
        if let Err(e) = parsed.record_type.validate() {
            tracing::warn!(name = %parsed.record_type.name, error = %e, "skipping an invalid record type declaration");
            return Ok(());
        }

        let name = parsed.record_type.name.clone();

        // Authoring time, not arrival time — see `config_projection::on_set`.
        let mut existing = db
            .query("SELECT <string> updated_at AS updated_at FROM type::record('record_types', $name) LIMIT 1")
            .bind(("name", name.clone()))
            .await?;
        let stored: Option<String> = existing.take("updated_at").unwrap_or(None);
        if let Some(stored) = stored
            && let Ok(stored_ts) = chrono::DateTime::parse_from_rfc3339(&stored)
            && stored_ts.with_timezone(&chrono::Utc) >= event.timestamp
        {
            return Ok(());
        }

        let declaration = serde_json::to_value(&parsed.record_type)
            .map_err(|e| EventError::Validation(format!("could not serialize record type: {e}")))?;

        db.query(
            "UPSERT type::record('record_types', $name) SET
                name = $name,
                declaration = $declaration,
                updated_at = type::datetime($ts)",
        )
        .bind(("name", name))
        .bind(("declaration", declaration))
        .bind(("ts", event.timestamp.to_rfc3339()))
        .await?
        .check()?;

        // `complete` is judged by the declaration in force, not the one in force when each
        // entry happened to be projected: arrival order differs per device, so that answer
        // diverged between devices. Writes `NotesProjection`'s table, which registers after this.
        if parsed.record_type.name == crate::record_type::JOURNAL {
            let required = parsed.record_type.required_keys();
            match recompute_journal_completeness(db, &required).await {
                Ok(n) if n > 0 => tracing::info!(flipped = n, "journal completeness re-judged"),
                Ok(_) => {}
                // A host without the notes projection has no such table: nothing to re-judge.
                Err(e) => tracing::warn!(error = %e, "could not re-judge journal completeness"),
            }
        }

        Ok(())
    }
}

/// Read one record type's current declaration, or `None` if it has never been
/// declared.
///
/// Callers that need a shape no matter what should use [`journal_record_type`],
/// which carries the migration fallback.
pub async fn load_record_type(db: &Database, name: &str) -> Result<Option<RecordType>, EventError> {
    RecordTypeProjection.init_schema(db).await?;

    let mut resp = db
        .query("SELECT declaration FROM type::record('record_types', $name) LIMIT 1")
        .bind(("name", name.to_string()))
        .await?;
    let rows: Vec<Option<serde_json::Value>> = resp.take("declaration").unwrap_or_default();
    let Some(Some(value)) = rows.into_iter().next() else {
        return Ok(None);
    };

    match serde_json::from_value::<RecordType>(value) {
        Ok(decl) => Ok(Some(decl)),
        Err(e) => {
            tracing::warn!(name, error = %e, "ignoring a record type row this build cannot read");
            Ok(None)
        }
    }
}

/// The journal's record type, with the fallback an undeclared log needs.
///
/// Falls back to the reflective preset on purpose: entries predating record types were written
/// under it, and the minimal preset would undo their auto-closes on replay. The startup seed
/// then makes the declaration explicit.
pub async fn journal_record_type(db: &Database) -> RecordType {
    match load_record_type(db, crate::record_type::JOURNAL).await {
        Ok(Some(decl)) => decl,
        Ok(None) => RecordType::journal_reflective(),
        Err(e) => {
            // A working app on the pre-record-type shape beats refusing to project.
            tracing::warn!(error = %e, "could not read the journal record type; using the pre-record-type shape");
            RecordType::journal_reflective()
        }
    }
}

/// Declare the journal's shape once, on the first launch that finds none declared.
///
/// An install with journal entries gets the reflective preset they were written under; a fresh
/// one gets the minimal preset. Safe every launch; two devices emit the same shape and the
/// authoring-time guard picks one. `None` when already declared.
pub async fn seed_journal_record_type(
    db: &Database,
    writer: &super::writer::EventWriter,
) -> Result<Option<RecordType>, EventError> {
    if load_record_type(db, crate::record_type::JOURNAL)
        .await?
        .is_some()
    {
        return Ok(None);
    }

    let mut resp = db
        .query("SELECT id FROM events WHERE event_type = 'journal_entry_created' LIMIT 1")
        .await?;
    let existing: Vec<serde_json::Value> = resp.take(0).unwrap_or_default();
    let preset = if existing.is_empty() {
        RecordType::journal_minimal()
    } else {
        RecordType::journal_reflective()
    };

    tracing::info!(
        preset = %preset.name,
        properties = preset.properties.len(),
        upgrade = !existing.is_empty(),
        "declaring the journal record type for the first time"
    );

    let mut seed = super::store::NewEvent::record_type_declared(writer.device_id(), preset.clone())
        .map_err(|e| {
            EventError::Validation(format!("could not build the declaration event: {e}"))
        })?;
    // Dated before any real declaration, so a default never outranks a shape someone chose:
    // a fresh install seeds before its first pull. A device with entries outranks a blank one.
    seed.timestamp = super::store::DEFAULT_AUTHORED_AT
        + chrono::Duration::seconds(i64::from(!existing.is_empty()));
    writer.append_new(seed).await.map_err(|e| match e {
        super::writer::WriteError::Event(e) => e,
        // `record_type_declared` is deliberately unowned, so the guard can
        // never refuse it — see `only_the_four_app_level_events_are_unowned`.
        other => EventError::Validation(other.to_string()),
    })?;

    Ok(Some(preset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::events::notes_projection::NotesProjection;
    use crate::events::projection::ProjectionRunner;
    use crate::events::store::{EventStore, NewEvent, SurrealEventStore};
    use crate::events::writer::EventWriter;
    use crate::record_type::{PropertyDecl, RecordType};
    use chrono::Utc;
    use std::sync::Arc;

    /// Every feature on: these tests exercise seeding, not the writer's guard,
    /// and `record_type_declared` is unowned so the guard never fires anyway.
    fn test_writer(store: &SurrealEventStore, runner: &ProjectionRunner) -> EventWriter {
        EventWriter::new(
            Arc::new(store.clone()) as Arc<dyn EventStore>,
            runner.clone(),
            crate::config::ALL_FEATURES.iter().copied().collect(),
            "d1",
        )
    }

    /// Every journal frontmatter shape the pre-record-type scanner was tested
    /// against, one per date. Deliberately the awkward ones: this corpus is what
    /// gives the migration assertion below its teeth.
    fn journal_corpus() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "2026-04-01",
                "---\ndate: 2026-04-01\ntags: [daily_note]\nhomework_for_life: a\ngrateful_for: b\nlearnt_today: c\n---\n\nbody",
            ),
            // Fence-less, the mobile-entry shape.
            (
                "2026-04-02",
                "homework_for_life: a\ngrateful_for: b\nlearnt_today: c\n\nbody",
            ),
            // Block-list tags — the shape that once terminated the scan early.
            (
                "2026-04-03",
                "---\ntags:\n  - daily_note\n  - reflections\nhomework_for_life: a\ngrateful_for: b\nlearnt_today: c\n---\nbody",
            ),
            // Reordered keys.
            (
                "2026-04-04",
                "---\nlearnt_today: c\ngrateful_for: b\ndate: 2026-04-04\nhomework_for_life: a\n---\nbody",
            ),
            // Blank lines inside the fence.
            (
                "2026-04-05",
                "---\nhomework_for_life: a\n\ngrateful_for: b\n\nlearnt_today: c\n---\nbody",
            ),
            // Incomplete: one property empty.
            (
                "2026-04-06",
                "---\nhomework_for_life: a\ngrateful_for:\nlearnt_today: c\n---\nbody",
            ),
            // Incomplete: one property absent entirely.
            (
                "2026-04-07",
                "---\nhomework_for_life: a\ngrateful_for: b\n---\nbody",
            ),
            // Body prose containing a colon — must not read as frontmatter.
            (
                "2026-04-08",
                "Meeting notes: discussed the roadmap\nMore body.",
            ),
            // Legacy Obsidian frontmatter alongside the reflections.
            (
                "2026-04-09",
                "---\naliases: [Apr 9]\nmood: 7\nhomework_for_life: a\ngrateful_for: b\nlearnt_today: c\n---\nbody",
            ),
        ]
    }

    fn journal_event(date: &str, raw_text: &str) -> NewEvent {
        NewEvent {
            id: None,
            event_type: "journal_entry_created".into(),
            aggregate_id: date.into(),
            timestamp: Utc::now(),
            device_id: "d1".into(),
            payload: serde_json::json!({
                "journal_id": date,
                "date": date,
                "raw_text": raw_text,
            }),
        }
    }

    /// Replay the corpus, optionally preceded by a declaration, and report
    /// `complete` per date in corpus order.
    async fn replay_completeness(declare: Option<RecordType>) -> Vec<(String, bool)> {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        let mut events = Vec::new();
        if let Some(decl) = declare {
            events.push(
                store
                    .append(NewEvent::record_type_declared("d1", decl).unwrap())
                    .await
                    .unwrap(),
            );
        }
        for (date, raw) in journal_corpus() {
            events.push(store.append(journal_event(date, raw)).await.unwrap());
        }
        runner.apply_events(&events).await.unwrap();

        let mut out = Vec::new();
        for (date, _) in journal_corpus() {
            let mut resp = db
                .query("SELECT complete FROM type::record('journal_entries', $date)")
                .bind(("date", date.to_string()))
                .await
                .unwrap();
            let complete: Option<bool> = resp.take("complete").unwrap();
            out.push((date.to_string(), complete.unwrap()));
        }
        out
    }

    /// The migration gate: real frontmatter shapes replayed with no declaration and with the
    /// reflective preset must give identical `complete`, or auto-close history silently changes.
    #[tokio::test]
    async fn declaring_the_reflective_preset_changes_no_existing_entry() {
        let before = replay_completeness(None).await;
        let after = replay_completeness(Some(RecordType::journal_reflective())).await;

        assert_eq!(
            before, after,
            "declaring the shipped default must not reinterpret a single existing entry"
        );
        // Guard the guard: a corpus where nothing is complete would pass vacuously.
        assert!(
            before.iter().any(|(_, c)| *c) && before.iter().any(|(_, c)| !*c),
            "the corpus must contain both complete and incomplete entries"
        );
    }

    #[tokio::test]
    async fn the_minimal_preset_completes_nothing() {
        // End-to-end cover for the vacuous-truth trap: with nothing required, an
        // entry whose reflections are all filled must still not read as complete,
        // or auto-close would sweep the entire back catalogue read-only.
        let with_minimal = replay_completeness(Some(RecordType::journal_minimal())).await;
        assert!(
            with_minimal.iter().all(|(_, complete)| !*complete),
            "nothing required means nothing finished: {with_minimal:?}"
        );
    }

    #[tokio::test]
    async fn a_declaration_re_judges_entries_projected_before_it() {
        // Arrival order differs per device: an entry projected before the declaration must
        // end up with the answer it gets when projected after it, on every device.
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        let raw = "---\nmood: 7\n---\nbody";
        let first = store
            .append(journal_event("2026-05-01", raw))
            .await
            .unwrap();
        runner.apply_events(&[first]).await.unwrap();
        assert!(
            !complete_on(&db, "2026-05-01").await,
            "guard the guard: under the fallback shape `mood` alone is incomplete"
        );

        // Now declare `mood` required, and write the same shape on a later date.
        let mood_type = RecordType {
            properties: vec![PropertyDecl::required_text("mood", "Mood")],
            ..RecordType::journal_minimal()
        };
        let declared = store
            .append(NewEvent::record_type_declared("d1", mood_type.clone()).unwrap())
            .await
            .unwrap();
        runner.apply_events(&[declared]).await.unwrap();
        let second = store
            .append(journal_event("2026-05-02", raw))
            .await
            .unwrap();
        runner.apply_events(&[second]).await.unwrap();

        assert!(
            complete_on(&db, "2026-05-01").await,
            "an entry projected before the declaration is re-judged by it"
        );
        assert!(complete_on(&db, "2026-05-02").await);

        // And back: a stricter shape takes completeness away again.
        let stricter = RecordType {
            properties: vec![
                PropertyDecl::required_text("mood", "Mood"),
                PropertyDecl::required_text("sleep", "Sleep"),
            ],
            ..mood_type
        };
        let declared = store
            .append(NewEvent::record_type_declared("d1", stricter).unwrap())
            .await
            .unwrap();
        runner.apply_events(&[declared]).await.unwrap();
        assert!(!complete_on(&db, "2026-05-01").await);
        assert!(!complete_on(&db, "2026-05-02").await);
    }

    async fn complete_on(db: &crate::db::Database, date: &str) -> bool {
        let mut resp = db
            .query("SELECT complete FROM type::record('journal_entries', $date)")
            .bind(("date", date.to_string()))
            .await
            .unwrap();
        let complete: Option<bool> = resp.take("complete").unwrap();
        complete.unwrap()
    }

    /// What a fresh install does: it seeds before its first pull, then pulls
    /// entries and the real declaration. The real one must win, and judge every entry.
    #[tokio::test]
    async fn a_fresh_install_ends_on_the_pulled_declaration_whatever_it_seeded() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        // Empty store: the seed picks minimal.
        let seeded = seed_journal_record_type(&db, &test_writer(&store, &runner))
            .await
            .unwrap()
            .expect("a fresh log must be seeded");
        assert_eq!(seeded, RecordType::journal_minimal());

        // The pull: entries first (projected under minimal, so none complete), then the
        // declaration another device made months ago.
        let entries = journal_corpus();
        let mut pulled = Vec::new();
        for (date, raw) in &entries {
            pulled.push(store.append(journal_event(date, raw)).await.unwrap());
        }
        runner.apply_events(&pulled).await.unwrap();
        assert!(
            !complete_on(&db, entries[0].0).await,
            "guard the guard: under minimal nothing is complete"
        );

        let mut real =
            NewEvent::record_type_declared("phone", RecordType::journal_reflective()).unwrap();
        real.timestamp = chrono::DateTime::parse_from_rfc3339("2026-09-07T10:54:29Z")
            .unwrap()
            .with_timezone(&Utc);
        let real = store.append(real).await.unwrap();
        runner.apply_events(&[real]).await.unwrap();

        assert_eq!(
            journal_record_type(&db).await,
            RecordType::journal_reflective(),
            "a real declaration outranks a seeded default, however late it arrives"
        );
        // The same answers a device that had the declaration all along gives.
        let expected = replay_completeness(Some(RecordType::journal_reflective())).await;
        for (date, complete) in expected {
            assert_eq!(complete_on(&db, &date).await, complete, "{date}");
        }
    }

    #[tokio::test]
    async fn a_seed_is_dated_as_a_default() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        seed_journal_record_type(&db, &test_writer(&store, &runner))
            .await
            .unwrap();
        let mut resp = db
            .query("SELECT VALUE <string> timestamp FROM events WHERE event_type = 'record_type_declared'")
            .await
            .unwrap();
        let stamps: Vec<String> = resp.take(0).unwrap();
        assert_eq!(stamps.len(), 1);
        let stamp = chrono::DateTime::parse_from_rfc3339(&stamps[0]).unwrap();
        assert_eq!(
            stamp.with_timezone(&Utc),
            crate::events::DEFAULT_AUTHORED_AT
        );
    }

    #[tokio::test]
    async fn a_seed_from_a_device_with_entries_outranks_one_from_a_blank_device() {
        // Neither is a choice, but a device holding entries knows their shape.
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        // This device is blank and seeds minimal at the default time.
        seed_journal_record_type(&db, &test_writer(&store, &runner))
            .await
            .unwrap();
        // An older device's seed: reflective, one second later.
        let mut other =
            NewEvent::record_type_declared("old", RecordType::journal_reflective()).unwrap();
        other.timestamp = crate::events::DEFAULT_AUTHORED_AT + chrono::Duration::seconds(1);
        let other = store.append(other).await.unwrap();
        runner.apply_events(&[other]).await.unwrap();

        assert_eq!(
            journal_record_type(&db).await,
            RecordType::journal_reflective()
        );
    }

    /// The upgrade path: the version bump replays the declarations, which heals flags a
    /// device projected under an earlier shape.
    #[tokio::test]
    async fn rebuilding_the_record_types_heals_stale_completeness() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        let declared = store
            .append(NewEvent::record_type_declared("d1", RecordType::journal_reflective()).unwrap())
            .await
            .unwrap();
        runner.apply_events(&[declared]).await.unwrap();
        let raw = "homework_for_life: a\ngrateful_for: b\nlearnt_today: c\n\nbody";
        let entry = store
            .append(journal_event("2026-04-01", raw))
            .await
            .unwrap();
        runner.apply_events(&[entry]).await.unwrap();
        assert!(complete_on(&db, "2026-04-01").await);

        // A flag judged under a shape no longer in force, as the previous version left it.
        db.query("UPDATE journal_entries SET complete = false")
            .await
            .unwrap()
            .check()
            .unwrap();

        runner
            .rebuild_only(&[RecordTypeProjection::NAME])
            .await
            .unwrap();
        assert!(
            complete_on(&db, "2026-04-01").await,
            "the replay re-judged it"
        );
    }

    #[tokio::test]
    async fn an_older_declaration_does_not_overwrite_a_newer_one() {
        // Sync is last-write-wins and events apply in arrival order, which differs
        // per device. A shape nobody revisits would otherwise sit differently on two
        // devices with nothing left to reconcile them — `config_projection`'s
        // reasoning, and it applies here for the same reason.
        let db = test_db().await;
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(RecordTypeProjection)]);
        runner.init_all().await.unwrap();
        let store = SurrealEventStore::new(db.clone());

        let mut newer =
            NewEvent::record_type_declared("d1", RecordType::journal_reflective()).unwrap();
        newer.timestamp = Utc::now();
        let mut older =
            NewEvent::record_type_declared("d2", RecordType::journal_minimal()).unwrap();
        older.timestamp = newer.timestamp - chrono::Duration::minutes(5);

        // Append the newer one first, so the older arrives second.
        let e1 = store.append(newer).await.unwrap();
        let e2 = store.append(older).await.unwrap();
        runner.apply_events(&[e1, e2]).await.unwrap();

        let loaded = load_record_type(&db, crate::record_type::JOURNAL)
            .await
            .unwrap()
            .expect("a declaration must be materialized");
        assert_eq!(
            loaded.required_keys().len(),
            3,
            "the later-authored declaration wins regardless of arrival order"
        );
    }

    #[tokio::test]
    async fn seeding_a_fresh_log_picks_the_minimal_preset() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        let seeded = seed_journal_record_type(&db, &test_writer(&store, &runner))
            .await
            .unwrap()
            .expect("a fresh log must be seeded");
        assert_eq!(seeded, RecordType::journal_minimal());
        assert_eq!(
            journal_record_type(&db).await,
            RecordType::journal_minimal(),
            "the seed must be readable through the projection immediately"
        );
    }

    #[tokio::test]
    async fn seeding_an_existing_log_keeps_the_shape_its_entries_were_written_under() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordTypeProjection), Box::new(NotesProjection)],
        );
        runner.init_all().await.unwrap();

        // An install that predates record types: entries in the log, no declaration.
        let raw = "---\nhomework_for_life: a\ngrateful_for: b\nlearnt_today: c\n---\nbody";
        let e = store
            .append(journal_event("2026-04-01", raw))
            .await
            .unwrap();
        runner.apply_events(&[e]).await.unwrap();

        let seeded = seed_journal_record_type(&db, &test_writer(&store, &runner))
            .await
            .unwrap()
            .expect("an upgrading log must be seeded");
        assert_eq!(
            seeded,
            RecordType::journal_reflective(),
            "an upgrade must inherit the shape its entries already have, not the minimal preset"
        );
    }

    #[tokio::test]
    async fn seeding_is_idempotent() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(RecordTypeProjection)]);
        runner.init_all().await.unwrap();

        assert!(
            seed_journal_record_type(&db, &test_writer(&store, &runner))
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            seed_journal_record_type(&db, &test_writer(&store, &runner))
                .await
                .unwrap()
                .is_none(),
            "a second launch must not append a second declaration"
        );
    }

    #[tokio::test]
    async fn an_undeclared_log_reads_as_the_pre_record_type_shape() {
        let db = test_db().await;
        RecordTypeProjection.init_schema(&db).await.unwrap();
        assert!(
            load_record_type(&db, crate::record_type::JOURNAL)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            journal_record_type(&db).await,
            RecordType::journal_reflective(),
            "the fallback is what keeps an upgrading install's entries validating"
        );
    }
}
