use std::collections::BTreeSet;

use async_trait::async_trait;

use crate::db::Database;

use super::store::{Event, EventError, EventStore, SurrealEventStore};

/// Events per page when replaying the log through projections.
///
/// Bounds peak memory, which is the point: reading the log whole peaked at
/// 1.3 GB on the S9. Large enough that the per-page round trip is noise
/// against the fold, small enough that a page is a few tens of megabytes.
const REPLAY_PAGE: u32 = 500;
/// A replay logs progress and memory this often, the only view of it on a phone.
const REPLAY_LOG_EVERY: usize = 500;

/// Where a projection's catch-up resumes: its last applied event's `(received_at, id)`.
type Mark = (chrono::DateTime<chrono::Utc>, String);

/// A projection transforms events into read-optimized views.
#[async_trait]
pub trait Projection: Send + Sync {
    /// Human-readable name for this projection.
    fn name(&self) -> &str;

    /// Schema version — bump when the projection logic changes.
    fn version(&self) -> u32;

    /// Apply a single event to this projection's read tables.
    async fn apply(&self, event: &Event, db: &Database) -> Result<(), EventError>;

    /// Initialize any tables/indexes this projection requires.
    async fn init_schema(&self, db: &Database) -> Result<(), EventError>;

    /// Delete all data from this projection's tables (used before rebuild).
    async fn clear_tables(&self, db: &Database) -> Result<(), EventError>;

    /// Full-text indexes this projection's tables can carry. Declared here rather than
    /// defined in `init_schema`, so each host keeps only those it queries.
    fn search_indexes(&self) -> &'static [SearchIndex] {
        &[]
    }
}

/// A full-text index on one field of a projection's table.
///
/// Every save re-indexes every term of the field, and the index keeps what each save
/// wrote: on a phone that never searches, the journal's index cost a rebuild 8x the
/// memory (`docs/src/queries.md`).
pub struct SearchIndex {
    pub table: &'static str,
    pub name: &'static str,
    pub field: &'static str,
    /// The sync server queries it as well as the agent.
    pub ledger: bool,
}

/// Which full-text indexes a host keeps: those its own code queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchIndexes {
    /// The app: its searches are plain `CONTAINS`, never full-text.
    None,
    /// The sync server: receipt hints match transaction descriptions.
    Ledger,
    /// The agent: assistant search reads every one.
    All,
}

impl SearchIndexes {
    fn keeps(self, index: &SearchIndex) -> bool {
        match self {
            Self::None => false,
            Self::Ledger => index.ledger,
            Self::All => true,
        }
    }
}

/// Define the indexes `keep` wants on `proj`'s tables and remove the rest.
pub async fn apply_search_indexes(
    db: &Database,
    proj: &dyn Projection,
    keep: SearchIndexes,
) -> Result<(), EventError> {
    for index in proj.search_indexes() {
        let (name, table) = (index.name, index.table);
        if keep.keeps(index) {
            db.query(format!(
                "DEFINE INDEX IF NOT EXISTS {name} ON {table}
                     FIELDS {field} FULLTEXT ANALYZER omni_text BM25 HIGHLIGHTS",
                field = index.field
            ))
            .await?
            .check()?;
            continue;
        }
        let mut info = db.query(format!("INFO FOR TABLE {table}")).await?;
        let info: Option<surrealdb::types::Value> = info.take(0)?;
        let present = info.is_some_and(|v| v.into_json_value()["indexes"].get(name).is_some());
        if present {
            let before = crate::process::rss_kb();
            db.query(format!("REMOVE INDEX {name} ON {table}"))
                .await?
                .check()?;
            tracing::info!(
                index = name,
                rss_before_kb = ?before,
                rss_kb = ?crate::process::rss_kb(),
                "removed a search index this host never queries"
            );
        }
    }
    Ok(())
}

/// `init_schema` plus every search index, for code that sets a projection up by hand.
pub async fn init_with_search(proj: &dyn Projection, db: &Database) -> Result<(), EventError> {
    proj.init_schema(db).await?;
    apply_search_indexes(db, proj, SearchIndexes::All).await
}

/// Runs projections over events, tracking which events have been processed.
///
/// Cheaply cloneable — the projection list is shared via `Arc`, and the
/// `Database` handle is its own `Clone`-able connection pool wrapper.
#[derive(Clone)]
pub struct ProjectionRunner {
    db: Database,
    projections: std::sync::Arc<Vec<Box<dyn Projection>>>,
    search: SearchIndexes,
}

impl ProjectionRunner {
    /// Keeps every search index; a host that queries fewer says so with
    /// [`Self::with_search_indexes`].
    pub fn new(db: Database, projections: Vec<Box<dyn Projection>>) -> Self {
        Self {
            db,
            projections: std::sync::Arc::new(projections),
            search: SearchIndexes::All,
        }
    }

    pub fn with_search_indexes(mut self, keep: SearchIndexes) -> Self {
        self.search = keep;
        self
    }

    async fn init_projection(&self, proj: &dyn Projection) -> Result<(), EventError> {
        proj.init_schema(&self.db).await?;
        apply_search_indexes(&self.db, proj, self.search).await
    }

    /// The database these projections write into.
    ///
    /// Exposed so an auto-import source can *read* the projections it feeds —
    /// chiefly to ask what it has already contributed before proposing more.
    /// Record that a full rebuild is owed, in the same breath as the deletion that
    /// owes it. [`Self::rebuild`] clears it; [`Self::init_all`] honours it.
    pub async fn mark_rebuild_owed(db: &Database) -> Result<(), EventError> {
        db.query(
            "DEFINE TABLE IF NOT EXISTS rebuild_owed SCHEMALESS;
             UPSERT rebuild_owed:wipe SET at = time::now()",
        )
        .await?
        .check()?;
        Ok(())
    }

    /// Sources hold a `ProjectionRunner` already, so this avoids threading a
    /// second `Database` through every source constructor.
    pub fn db(&self) -> &Database {
        &self.db
    }

    /// Initialize all projection schemas and the projection_versions tracking table.
    pub async fn init_all(&self) -> Result<(), EventError> {
        self.db
            .query(
                "DEFINE TABLE IF NOT EXISTS projection_versions SCHEMAFULL;
                 DEFINE FIELD IF NOT EXISTS name ON projection_versions TYPE string;
                 DEFINE FIELD IF NOT EXISTS version ON projection_versions TYPE int;
                 DEFINE FIELD IF NOT EXISTS last_event_id ON projection_versions TYPE string;
                 -- Catch-up watermark. `last_event_id` cannot serve as one: ids
                 -- are ULIDs minted by whichever device authored the event and
                 -- kept through sync, so they are not monotonic in *this* store's
                 -- insertion order. `received_at` is, because this node stamps it.
                 DEFINE FIELD IF NOT EXISTS last_received_at ON projection_versions TYPE option<datetime>;
                 DEFINE INDEX IF NOT EXISTS idx_pv_name ON projection_versions FIELDS name UNIQUE;
                 DEFINE TABLE IF NOT EXISTS rebuild_owed SCHEMALESS;",
            )
            .await?
            .check()?;

        // A pulled server wipe deleted events this store's tables still show. The
        // rebuild that removes them is owed until it completes, across a kill.
        let mut owed = self
            .db
            .query("SELECT VALUE id FROM rebuild_owed LIMIT 1")
            .await?;
        let owed: Vec<surrealdb::types::RecordId> = owed.take(0).unwrap_or_default();
        if !owed.is_empty() {
            tracing::info!(
                rss_kb = ?crate::process::rss_kb(),
                "a rebuild after a server wipe was owed; running it"
            );
            return self.rebuild().await;
        }

        let mut stale: Vec<String> = Vec::new();

        for proj in self.projections.iter() {
            self.init_projection(proj.as_ref()).await?;

            let name = proj.name().to_string();
            let version = proj.version();

            // Read the stored version BEFORE overwriting it. `version()` was
            // write-only: it was recorded and never compared, so bumping it did
            // nothing at all and stale rows produced by superseded logic survived
            // forever. `NotesProjection` and `RoutinesProjection` both sat at 2
            // with no rebuild behind them.
            let mut resp = self
                .db
                .query("SELECT version FROM projection_versions WHERE name = $name LIMIT 1")
                .bind(("name", name.clone()))
                .await?;
            let stored: Option<i64> = resp.take("version").unwrap_or(None);
            if let Some(stored) = stored
                && stored != i64::from(version)
            {
                stale.push(name.clone());
            }

            // Seed `last_received_at` on first sight; `stored` tells the two cases apart:
            // - no row: never ran, so replay the whole log (a `now` seed silently skipped the
            //   cold-start backfill forever);
            // - row with the field NONE: an upgrading install, already caught up.
            let seed = if stored.is_none() {
                chrono::DateTime::UNIX_EPOCH
            } else {
                chrono::Utc::now()
            };
            self.db
                .query(
                    "UPSERT projection_versions SET
                        name = $name,
                        version = $version,
                        last_event_id = last_event_id ?? '',
                        last_received_at = last_received_at ?? type::datetime($seed)
                     WHERE name = $name",
                )
                .bind(("name", name))
                .bind(("version", version))
                .bind(("seed", seed.to_rfc3339()))
                .await?
                .check()?;
        }

        // After the version loop, so a projection seen for the first time has its
        // schema and row before it is rebuilt.
        let wiped = self.stale_after_wipes().await?;
        if !wiped.is_empty() {
            tracing::info!(
                projections = ?wiped,
                "a wipe landed while these were not maintained — rebuilding them"
            );
        }
        for name in wiped {
            if !stale.contains(&name) {
                stale.push(name);
            }
        }

        if !stale.is_empty() {
            tracing::info!(
                projections = ?stale,
                "rebuilding stale projections from the event log"
            );
            // Only the stale ones. This called `rebuild()` and so wiped every
            // registered projection over one version bump.
            let stale_names: Vec<&str> = stale.iter().map(String::as_str).collect();
            self.rebuild_only(&stale_names).await?;
            // No early return: a projection first seen this launch still needs the
            // catch-up below, and returning here left a cold agent's notes empty.
        }

        let caught_up = self.catch_up().await?;
        if caught_up > 0 {
            tracing::info!(
                events = caught_up,
                "replayed events the projections had missed"
            );
        }

        Ok(())
    }

    /// Replay events that were durably appended but never projected.
    ///
    /// An append and its projection fold are not atomic, so a crash or Android kill between them
    /// left the event stored and unprojected until this. Resilient: one bad old event must not
    /// block the backlog.
    async fn catch_up(&self) -> Result<usize, EventError> {
        // Filtered, in Rust, to registered projections: a de-registered one's frozen mark would
        // make `min()` replay the log every launch. The freeze itself is correct, letting a
        // re-enabled feature replay from the right point. The derive needs `SurrealValue` in scope.
        use surrealdb::types::SurrealValue;

        /// One watermark row. Read as a row rather than as two column vectors so
        /// a name can never be paired with another projection's mark.
        #[derive(SurrealValue)]
        struct Watermark {
            name: Option<String>,
            lr: Option<String>,
            lid: Option<String>,
        }

        let mut resp = self
            .db
            .query(
                "SELECT name, <string> last_received_at AS lr, last_event_id AS lid
                 FROM projection_versions",
            )
            .await?;
        let rows: Vec<Watermark> = resp.take(0).unwrap_or_default();

        let registered: std::collections::BTreeSet<&str> =
            self.projections.iter().map(|p| p.name()).collect();

        // Each mark is a keyset cursor, `(received_at, id)`: a timestamp alone, sitting on a shared
        // `received_at`, either re-applies its neighbours or skips them.
        let marks: Vec<(String, Mark)> = rows
            .into_iter()
            .filter_map(|row| {
                let name = row.name.filter(|name| registered.contains(name.as_str()))?;
                let at = chrono::DateTime::parse_from_rfc3339(row.lr.as_deref()?)
                    .ok()
                    .map(|dt| dt.with_timezone(&chrono::Utc))?;
                Some((name, (at, row.lid.unwrap_or_default())))
            })
            .collect();
        if marks.is_empty() {
            return Ok(0);
        }

        let (seen, failed) = self.replay_after_marks(&marks, REPLAY_PAGE).await?;
        if failed > 0 {
            tracing::warn!(failed, "some events could not be replayed during catch-up");
        }
        Ok(seen)
    }

    /// One pass over the log from the oldest mark, each projection handed only the events after
    /// its own. Returns `(events read, failed applies)`. A new projection replays history alone:
    /// replaying it through every caught-up neighbour cost a phone minutes on first launch.
    async fn replay_after_marks(
        &self,
        marks: &[(String, Mark)],
        page_size: u32,
    ) -> Result<(usize, usize), EventError> {
        let store = SurrealEventStore::new(self.db.clone());
        let mut cursor = marks.iter().map(|(_, mark)| mark.clone()).min();
        let (mut seen, mut failed) = (0usize, 0usize);

        loop {
            let borrowed = cursor.as_ref().map(|(at, id)| (*at, id.as_str()));
            let page = store.get_page_after(borrowed, page_size).await?;
            let Some(last) = page.last() else { break };
            cursor = Some((
                last.received_at.unwrap_or_else(chrono::Utc::now),
                last.id.clone(),
            ));
            seen += page.len();
            for (name, (at, id)) in marks {
                let after: Vec<Event> = page
                    .iter()
                    .filter(|e| {
                        let position = e.received_at.unwrap_or(chrono::DateTime::UNIX_EPOCH);
                        (position, e.id.as_str()) > (*at, id.as_str())
                    })
                    .cloned()
                    .collect();
                if !after.is_empty() {
                    failed += self
                        .apply_events_scoped(&after, Some(&[name.as_str()]))
                        .await;
                }
            }
        }

        Ok((seen, failed))
    }

    /// Apply a batch of events through all matching projections, fail-fast:
    /// the first projection error aborts the batch and propagates.
    ///
    /// Right for a local command, whose user should see the failure. Sync pulls use
    /// [`apply_events_resilient`], so one bad remote event cannot strand the batch.
    pub async fn apply_events(&self, events: &[Event]) -> Result<(), EventError> {
        for event in events {
            for proj in self.projections.iter() {
                proj.apply(event, &self.db).await?;
            }
        }

        // Update last_event_id once after all events are applied
        if let Some(last) = events.last() {
            self.advance_bookmark(last).await?;
        }

        Ok(())
    }

    /// Apply a batch best-effort: a single failing event is logged and
    /// skipped rather than aborting the batch. Returns the count of events that
    /// failed to apply (`0` = all clean).
    ///
    /// The sync-pull path. Safe because pulled events are already stored, so a skipped one is
    /// recovered by a rebuild, and the advanced cursor then means "applied all we could".
    pub async fn apply_events_resilient(&self, events: &[Event]) -> usize {
        self.apply_events_scoped(events, None).await
    }

    /// As [`Self::apply_events_resilient`], restricted to the named projections.
    ///
    /// `only: None` means every registered projection. The bookmark is scoped
    /// with the apply and not separately: advancing a projection's bookmark past
    /// events it never folded is how `catch_up` comes to skip them for good.
    async fn apply_events_scoped(&self, events: &[Event], only: Option<&[&str]>) -> usize {
        let selected = |name: &str| only.is_none_or(|names| names.contains(&name));
        let mut failed = 0usize;
        let mut last_applied: Option<&Event> = None;

        for event in events {
            let mut event_ok = true;
            for proj in self.projections.iter().filter(|p| selected(p.name())) {
                if let Err(e) = proj.apply(event, &self.db).await {
                    tracing::warn!(
                        event_id = %event.id,
                        event_type = %event.event_type,
                        aggregate_id = %event.aggregate_id,
                        projection = proj.name(),
                        error = %e,
                        "projection apply failed during sync; skipping event (best-effort)"
                    );
                    event_ok = false;
                    // Keep going — sibling projections are independent and may
                    // still apply this event cleanly.
                }
            }
            if event_ok {
                last_applied = Some(event);
            } else {
                failed += 1;
            }
        }

        // Bookkeeping only (not the sync cursor): point at the last fully-applied
        // event. Best-effort — a failure here shouldn't fail the whole apply.
        if let Some(ev) = last_applied
            && let Err(e) = self.advance_bookmark_scoped(ev, only).await
        {
            tracing::warn!(error = %e, "failed to advance projection last_event_id after sync apply");
        }

        failed
    }

    /// Fold the log through the selected projections one page at a time,
    /// resuming strictly after `after`. Returns `(events seen, events skipped)`.
    ///
    /// Paged, since a whole log peaked at 1.3 GB on a phone; the fold keeps no cross-event state,
    /// so it is the same computation. The bookmark advances per page, so a killed rebuild resumes.
    async fn replay_paged(
        &self,
        after: Option<(chrono::DateTime<chrono::Utc>, String)>,
        only: Option<&[&str]>,
        page_size: u32,
    ) -> Result<(usize, usize), EventError> {
        let store = SurrealEventStore::new(self.db.clone());
        let mut cursor = after;
        let (mut seen, mut failed) = (0usize, 0usize);

        loop {
            let borrowed = cursor.as_ref().map(|(at, id)| (*at, id.as_str()));
            let page = store.get_page_after(borrowed, page_size).await?;
            let Some(last) = page.last() else { break };
            cursor = Some((
                last.received_at.unwrap_or_else(chrono::Utc::now),
                last.id.clone(),
            ));
            seen += page.len();
            failed += self.apply_events_scoped(&page, only).await;
            if seen / REPLAY_LOG_EVERY != (seen - page.len()) / REPLAY_LOG_EVERY {
                tracing::info!(events = seen, rss_kb = ?crate::process::rss_kb(), "replaying");
            }
        }

        Ok((seen, failed))
    }

    /// Point every projection's bookmark at `event`.
    ///
    /// `last_received_at` is the one that matters — it is what `catch_up` reads.
    /// `last_event_id` is kept for diagnostics.
    async fn advance_bookmark(&self, event: &Event) -> Result<(), EventError> {
        self.advance_bookmark_scoped(event, None).await
    }

    /// As [`Self::advance_bookmark`], restricted to the named projections.
    async fn advance_bookmark_scoped(
        &self,
        event: &Event,
        only: Option<&[&str]>,
    ) -> Result<(), EventError> {
        let received = event
            .received_at
            .unwrap_or_else(chrono::Utc::now)
            .to_rfc3339();
        for proj in self
            .projections
            .iter()
            .filter(|p| only.is_none_or(|names| names.contains(&p.name())))
        {
            let name = proj.name().to_string();
            self.db
                .query(
                    "UPDATE projection_versions SET
                        last_event_id = $event_id,
                        last_received_at = type::datetime($received)
                     WHERE name = $name",
                )
                .bind(("event_id", event.id.clone()))
                .bind(("received", received.clone()))
                .bind(("name", name))
                .await?
                .check()?;
        }
        Ok(())
    }

    /// Rebuild all projections from scratch by replaying all events.
    ///
    /// Wanted by `wipe_all_data`, which really does mean all of them. A version
    /// bump wants [`Self::rebuild_only`] instead — see the note there.
    pub async fn rebuild(&self) -> Result<(), EventError> {
        self.rebuild_inner(None).await?;
        self.db
            .query("DEFINE TABLE IF NOT EXISTS rebuild_owed SCHEMALESS; DELETE rebuild_owed")
            .await?
            .check()?;
        Ok(())
    }

    /// Rebuild only the named projections, leaving the others as they are.
    ///
    /// For a version bump: [`Self::rebuild`] wiped every projection for one stale one. An unknown
    /// name is ignored, since a feature-gated build registers a subset.
    pub async fn rebuild_only(&self, names: &[&str]) -> Result<(), EventError> {
        self.rebuild_inner(Some(names)).await
    }

    async fn rebuild_inner(&self, only: Option<&[&str]>) -> Result<(), EventError> {
        let selected: Vec<String> = self
            .projections
            .iter()
            .filter(|p| only.is_none_or(|names| names.contains(&p.name())))
            .map(|p| p.name().to_string())
            .collect();
        // Bookmarks back to the start before anything is cleared. A kill between
        // the clear and the first page left them at the head, so the next launch
        // found nothing to replay and the tables stayed partial (L-W13).
        self.db
            .query(
                "UPDATE projection_versions SET last_event_id = '',
                    last_received_at = type::datetime($epoch)
                 WHERE name IN $names",
            )
            .bind(("epoch", chrono::DateTime::UNIX_EPOCH.to_rfc3339()))
            .bind(("names", selected))
            .await?
            .check()?;

        // Schema first, then clear. A rebuild owed from a pulled wipe runs before
        // a fresh store has any table, and SurrealDB 3 refuses a DELETE on an
        // undefined one: the agent's first start after a wipe looped on it (B4).
        let mut rebuilding: Vec<&str> = Vec::new();
        for proj in self
            .projections
            .iter()
            .filter(|p| only.is_none_or(|names| names.contains(&p.name())))
        {
            self.init_projection(proj.as_ref()).await?;
            proj.clear_tables(&self.db).await?;
            tracing::info!(projection = proj.name(), rss_kb = ?crate::process::rss_kb(), "cleared");
            rebuilding.push(proj.name());
        }
        tracing::info!(
            projections = ?rebuilding,
            of = self.projections.len(),
            page = REPLAY_PAGE,
            rss_kb = ?crate::process::rss_kb(),
            "rebuilding projections from the event log"
        );

        // Replay resiliently, NOT fail-fast. `clear_tables` has already run, so
        // a mid-replay error under `apply_events` left every projection wiped —
        // the opposite of what a rebuild is for, and unrecoverable without a
        // second successful rebuild.
        //
        // `None` starts at the beginning of the log rather than at an epoch
        // timestamp, so a row with no `received_at` cannot fall outside it.
        let (seen, failed) = self.replay_paged(None, only, REPLAY_PAGE).await?;
        if failed > 0 {
            tracing::warn!(failed, total = seen, "events skipped during rebuild");
        }
        tracing::info!(
            events = seen,
            failed,
            rss_kb = ?crate::process::rss_kb(),
            "rebuild complete"
        );

        let rebuilt: Vec<String> = rebuilding.iter().map(|n| n.to_string()).collect();
        self.mark_rebuilt_after_wipes(&rebuilt).await
    }

    /// Feature wipes in this store's log, each with the projections it touched.
    ///
    /// A wipe with no named feature (a device's local wipe of everything) touches
    /// nothing here: `wipe_all_data` clears every table itself.
    async fn wipes_in_log(&self) -> Result<Vec<(String, BTreeSet<&'static str>)>, EventError> {
        let mut resp = self
            .db
            .query(
                "SELECT meta::id(id) AS eid, payload FROM events WHERE event_type = 'data_wiped'",
            )
            .await?;
        let rows: Vec<surrealdb::types::Value> = resp.take(0)?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let row = row.into_json_value();
                let id = row["eid"].as_str()?.to_string();
                let wipe: super::DataWipedPayload =
                    serde_json::from_value(row["payload"].clone()).ok()?;
                let touched: BTreeSet<&'static str> = wipe
                    .known_features()
                    .into_iter()
                    .flat_map(|f| super::registry::owned_projections(f).iter().copied())
                    .collect();
                (!touched.is_empty()).then_some((id, touched))
            })
            .collect())
    }

    /// Record that `names` were rebuilt over a log holding every wipe now in it.
    async fn mark_rebuilt_after_wipes(&self, names: &[String]) -> Result<(), EventError> {
        for (wipe, _) in self.wipes_in_log().await? {
            for name in names {
                self.db
                    .query(
                        "DEFINE TABLE IF NOT EXISTS wipe_rebuilt SCHEMALESS;
                         UPSERT type::record('wipe_rebuilt', $key) SET wipe = $wipe, projection = $name",
                    )
                    .bind(("key", format!("{wipe}/{name}")))
                    .bind(("wipe", wipe.clone()))
                    .bind(("name", name.clone()))
                    .await?
                    .check()?;
            }
        }
        Ok(())
    }

    /// Registered projections a wipe in the log touched that have not been rebuilt
    /// since. A projection registered only after the wipe, because its feature was
    /// off, still holds the rows the wipe removed from the log.
    async fn stale_after_wipes(&self) -> Result<Vec<String>, EventError> {
        let wipes = self.wipes_in_log().await?;
        if wipes.is_empty() {
            return Ok(Vec::new());
        }
        let mut resp = self
            .db
            .query(
                "DEFINE TABLE IF NOT EXISTS wipe_rebuilt SCHEMALESS;
                 SELECT VALUE meta::id(id) FROM wipe_rebuilt",
            )
            .await?;
        let done: BTreeSet<String> = resp.take::<Vec<String>>(1)?.into_iter().collect();
        let mut stale = BTreeSet::new();
        for (wipe, touched) in &wipes {
            for proj in self
                .projections
                .iter()
                .filter(|p| touched.contains(p.name()))
            {
                if !done.contains(&format!("{wipe}/{}", proj.name())) {
                    stale.insert(proj.name().to_string());
                }
            }
        }
        Ok(stale.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::events::store::{EventStore, NewEvent};
    use chrono::Utc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct CountingProjection {
        applied: Arc<AtomicU32>,
    }

    #[async_trait]
    impl Projection for CountingProjection {
        fn name(&self) -> &str {
            "counting"
        }

        fn version(&self) -> u32 {
            1
        }

        async fn apply(&self, _event: &Event, _db: &Database) -> Result<(), EventError> {
            self.applied.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn init_schema(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }

        async fn clear_tables(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
    }

    /// Counts good applies but returns an error for any event whose
    /// `event_type` is `"boom"` — models a single malformed/colliding event in
    /// a pulled batch.
    struct FlakyProjection {
        applied: Arc<AtomicU32>,
    }

    #[async_trait]
    impl Projection for FlakyProjection {
        fn name(&self) -> &str {
            "flaky"
        }
        fn version(&self) -> u32 {
            1
        }
        async fn apply(&self, event: &Event, _db: &Database) -> Result<(), EventError> {
            if event.event_type == "boom" {
                return Err(EventError::Validation("boom".into()));
            }
            self.applied.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn init_schema(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
        async fn clear_tables(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
    }

    fn ev(id: &str, event_type: &str) -> Event {
        Event {
            id: id.into(),
            event_type: event_type.into(),
            aggregate_id: "agg".into(),
            timestamp: Utc::now(),
            device_id: "d1".into(),
            payload: serde_json::json!({}),
            received_at: None,
        }
    }

    /// Records which events it saw, in order, so a page walk can be compared
    /// against the one unbounded read it replaces.
    struct RecordingProjection {
        seen: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Projection for RecordingProjection {
        fn name(&self) -> &str {
            "recording"
        }
        fn version(&self) -> u32 {
            1
        }
        async fn apply(&self, event: &Event, _db: &Database) -> Result<(), EventError> {
            self.seen.lock().unwrap().push(event.aggregate_id.clone());
            Ok(())
        }
        async fn init_schema(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
        async fn clear_tables(&self, _db: &Database) -> Result<(), EventError> {
            self.seen.lock().unwrap().clear();
            Ok(())
        }
    }

    /// "recording", dying where a kill would land: in the clear, before any replay.
    struct KilledInRebuild;

    #[async_trait]
    impl Projection for KilledInRebuild {
        fn name(&self) -> &str {
            "recording"
        }
        fn version(&self) -> u32 {
            1
        }
        async fn apply(&self, _event: &Event, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
        async fn init_schema(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
        async fn clear_tables(&self, _db: &Database) -> Result<(), EventError> {
            Err(EventError::Validation("killed".into()))
        }
    }

    /// L-W13: a rebuild cut off after its clear left the bookmark at the head, so
    /// the next launch replayed nothing and the tables stayed empty.
    #[tokio::test]
    async fn a_rebuild_cut_off_is_finished_by_the_next_launch() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        for i in 0..3 {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: format!("agg-{i}"),
                    timestamp: Utc::now(),
                    device_id: "d1".into(),
                    payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
                })
                .await
                .unwrap();
        }
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let first =
            vec![Box::new(RecordingProjection { seen: seen.clone() }) as Box<dyn Projection>];
        ProjectionRunner::new(db.clone(), first)
            .init_all()
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 3);

        let killed = ProjectionRunner::new(db.clone(), vec![Box::new(KilledInRebuild)]);
        assert!(killed.rebuild().await.is_err());

        let after = Arc::new(std::sync::Mutex::new(Vec::new()));
        let next = vec![Box::new(RecordingProjection {
            seen: after.clone(),
        }) as Box<dyn Projection>];
        ProjectionRunner::new(db, next).init_all().await.unwrap();
        assert_eq!(
            after.lock().unwrap().len(),
            3,
            "the next launch replays from the start"
        );
    }

    /// L-W14: a wipe's rebuild owed when the app died runs at the next launch,
    /// and once done is not run again.
    #[tokio::test]
    async fn an_owed_rebuild_runs_at_the_next_launch_once() {
        let db = test_db().await;
        SurrealEventStore::new(db.clone())
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "agg".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
            })
            .await
            .unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(RecordingProjection { seen: seen.clone() })],
        );
        runner.init_all().await.unwrap();
        seen.lock().unwrap().push("stale row".into());

        ProjectionRunner::mark_rebuild_owed(&db).await.unwrap();
        runner.init_all().await.unwrap();
        assert_eq!(*seen.lock().unwrap(), ["agg"], "cleared and replayed");

        seen.lock().unwrap().push("kept".into());
        runner.init_all().await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2, "the debt was paid once");
    }

    /// B4: an agent's first start after a server wipe pulls the wipe, owes a
    /// rebuild, and runs it before any projection table exists. Clearing first
    /// failed on the undefined table, every start, so it never came up.
    #[tokio::test]
    async fn an_owed_rebuild_on_a_store_with_no_tables_yet_succeeds() {
        let db = test_db().await;
        ProjectionRunner::mark_rebuild_owed(&db).await.unwrap();
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(crate::events::RecordTypeProjection)],
        );
        runner
            .init_all()
            .await
            .expect("a fresh store pays an owed rebuild");
        db.query("SELECT * FROM record_types")
            .await
            .unwrap()
            .check()
            .expect("the table exists after the rebuild");
    }

    /// The equivalence the whole change rests on: folding the log in pages is
    /// the same computation as folding it whole, at every page size, because
    /// the fold is per event and keeps no cross-event state.
    #[tokio::test]
    async fn a_paged_replay_folds_exactly_what_an_unbounded_one_would() {
        let expected: Vec<String> = (0..9).map(|i| format!("agg-{i:02}")).collect();

        for page in [1u32, 2, 4, 9, 100] {
            let db = test_db().await;
            let store = SurrealEventStore::new(db.clone());
            for id in &expected {
                store
                    .append(NewEvent {
                        id: None,
                        event_type: "note_created".into(),
                        aggregate_id: id.clone(),
                        timestamp: Utc::now(),
                        device_id: "d1".into(),
                        payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
                    })
                    .await
                    .unwrap();
            }

            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let runner = ProjectionRunner::new(
                db,
                vec![Box::new(RecordingProjection { seen: seen.clone() })],
            );
            runner.init_all().await.unwrap();
            seen.lock().unwrap().clear();

            let (count, failed) = runner.replay_paged(None, None, page).await.unwrap();
            assert_eq!(failed, 0, "page {page}");
            assert_eq!(count, expected.len(), "page {page} saw the wrong count");
            assert_eq!(
                *seen.lock().unwrap(),
                expected,
                "page {page} folded the wrong events, or out of order"
            );
        }
    }

    /// A projection whose `version()` the test can move.
    struct VersionedProjection {
        applied: Arc<AtomicU32>,
        version: u32,
    }

    #[async_trait]
    impl Projection for VersionedProjection {
        fn name(&self) -> &str {
            "versioned"
        }
        fn version(&self) -> u32 {
            self.version
        }
        async fn apply(&self, _event: &Event, _db: &Database) -> Result<(), EventError> {
            self.applied.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn init_schema(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
        async fn clear_tables(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
    }

    /// Like `VersionedProjection` but named per instance, and it counts the wipe.
    ///
    /// `cleared` is the assertion that matters for `rebuild_only`: a projection
    /// nobody bumped must not have its tables emptied.
    struct NamedProjection {
        name: &'static str,
        version: u32,
        applied: Arc<AtomicU32>,
        cleared: Arc<AtomicU32>,
    }

    #[async_trait]
    impl Projection for NamedProjection {
        fn name(&self) -> &str {
            self.name
        }
        fn version(&self) -> u32 {
            self.version
        }
        async fn apply(&self, _event: &Event, _db: &Database) -> Result<(), EventError> {
            self.applied.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn init_schema(&self, _db: &Database) -> Result<(), EventError> {
            Ok(())
        }
        async fn clear_tables(&self, _db: &Database) -> Result<(), EventError> {
            self.cleared.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// One stale projection must not wipe its neighbours.
    ///
    /// The version check called `rebuild()`, which clears and replays every
    /// registered projection. On a device that is a multi-minute blank screen, and
    /// an Android process kill partway through leaves all of them empty with no
    /// recovery but another full rebuild.
    #[tokio::test]
    async fn a_version_bump_rebuilds_only_the_stale_projection() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let (a_applied, a_cleared) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (b_applied, b_cleared) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));

        let pair = |a_version: u32, b_version: u32| -> Vec<Box<dyn Projection>> {
            vec![
                Box::new(NamedProjection {
                    name: "alpha",
                    version: a_version,
                    applied: a_applied.clone(),
                    cleared: a_cleared.clone(),
                }),
                Box::new(NamedProjection {
                    name: "beta",
                    version: b_version,
                    applied: b_applied.clone(),
                    cleared: b_cleared.clone(),
                }),
            ]
        };

        let runner = ProjectionRunner::new(db.clone(), pair(1, 1));
        runner.init_all().await.unwrap();
        let stored = store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({}),
            })
            .await
            .unwrap();
        runner.apply_events(&[stored]).await.unwrap();
        assert_eq!(a_applied.load(Ordering::SeqCst), 1);
        assert_eq!(b_applied.load(Ordering::SeqCst), 1);

        // Bump `alpha` only.
        let bumped = ProjectionRunner::new(db.clone(), pair(2, 1));
        bumped.init_all().await.unwrap();

        assert_eq!(
            a_cleared.load(Ordering::SeqCst),
            1,
            "the stale projection should have been wiped and replayed"
        );
        assert_eq!(
            a_applied.load(Ordering::SeqCst),
            2,
            "the stale projection should have replayed the log"
        );
        assert_eq!(
            b_cleared.load(Ordering::SeqCst),
            0,
            "a projection nobody bumped must not be wiped"
        );
        assert_eq!(
            b_applied.load(Ordering::SeqCst),
            1,
            "a projection nobody bumped must not replay"
        );
    }

    /// `wipe_all_data`'s path still wants everything, and its bookmark with it.
    #[tokio::test]
    async fn a_full_rebuild_still_covers_every_projection() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let (a_applied, a_cleared) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (b_applied, b_cleared) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![
                Box::new(NamedProjection {
                    name: "alpha",
                    version: 1,
                    applied: a_applied.clone(),
                    cleared: a_cleared.clone(),
                }),
                Box::new(NamedProjection {
                    name: "beta",
                    version: 1,
                    applied: b_applied.clone(),
                    cleared: b_cleared.clone(),
                }),
            ],
        );
        runner.init_all().await.unwrap();
        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({}),
            })
            .await
            .unwrap();

        runner.rebuild().await.unwrap();
        assert_eq!(a_cleared.load(Ordering::SeqCst), 1);
        assert_eq!(b_cleared.load(Ordering::SeqCst), 1);
        assert_eq!(a_applied.load(Ordering::SeqCst), 1);
        assert_eq!(b_applied.load(Ordering::SeqCst), 1);
    }

    /// An event appended but never projected must be replayed at next startup.
    ///
    /// Pins the crash window between an append and its projection fold, which used to lose the
    /// projection update until a full wipe.
    #[tokio::test]
    async fn startup_replays_events_that_were_appended_but_never_projected() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let counter = Arc::new(AtomicU32::new(0));

        {
            let runner = ProjectionRunner::new(
                db.clone(),
                vec![Box::new(CountingProjection {
                    applied: counter.clone(),
                })],
            );
            runner.init_all().await.unwrap();
        }

        // Simulate the crash window: the event lands in the store, and the
        // process dies before `apply_events` runs.
        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({}),
            })
            .await
            .unwrap();
        assert_eq!(counter.load(Ordering::SeqCst), 0, "nothing projected yet");

        // Next launch.
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(CountingProjection {
                applied: counter.clone(),
            })],
        );
        runner.init_all().await.unwrap();

        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "the un-projected event was never replayed"
        );

        // And it is not replayed a second time on the launch after that.
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(CountingProjection {
                applied: counter.clone(),
            })],
        );
        runner.init_all().await.unwrap();
        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "catch-up replayed an already-applied event"
        );
    }

    /// Events already in the store when a projection is registered for the
    /// first time must be projected, not skipped.
    ///
    /// The cold-start order the agent uses (`pull_only`, then the runner). A first-sight seed of
    /// `now` lands past the pulled events, silently skipping them forever.
    #[tokio::test]
    async fn a_first_registration_projects_a_log_that_already_has_events() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let counter = Arc::new(AtomicU32::new(0));

        // The backfill: events land before any projection has been registered.
        for i in 0..3 {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: format!("n{i}"),
                    timestamp: Utc::now(),
                    device_id: "other-device".into(),
                    payload: serde_json::json!({}),
                })
                .await
                .unwrap();
        }

        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(CountingProjection {
                applied: counter.clone(),
            })],
        );
        runner.init_all().await.unwrap();

        assert_eq!(
            counter.load(Ordering::SeqCst),
            3,
            "a backfilled log was never projected: the first-sight watermark was \
             seeded past the events already in the store"
        );

        // And the mark is now genuinely caught up, so the next launch is quiet.
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(CountingProjection {
                applied: counter.clone(),
            })],
        );
        runner.init_all().await.unwrap();
        assert_eq!(
            counter.load(Ordering::SeqCst),
            3,
            "the backfill replayed a second time"
        );
    }

    /// A de-registered projection's frozen mark must not drive `min()`. The second half pins the
    /// freeze: re-registering replays what it missed, which makes a feature toggle non-destructive.
    #[tokio::test]
    async fn a_deregistered_projection_neither_forces_nor_loses_a_replay() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let counting = Arc::new(AtomicU32::new(0));
        let flaky = Arc::new(AtomicU32::new(0));

        let both = || {
            ProjectionRunner::new(
                db.clone(),
                vec![
                    Box::new(CountingProjection {
                        applied: counting.clone(),
                    }) as Box<dyn Projection>,
                    Box::new(FlakyProjection {
                        applied: flaky.clone(),
                    }),
                ],
            )
        };
        let counting_only = || {
            ProjectionRunner::new(
                db.clone(),
                vec![Box::new(CountingProjection {
                    applied: counting.clone(),
                }) as Box<dyn Projection>],
            )
        };

        // Launch 1: both features on, so both rows exist and are current.
        both().init_all().await.unwrap();

        for i in 0..3 {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: format!("n{i}"),
                    timestamp: Utc::now(),
                    device_id: "d1".into(),
                    payload: serde_json::json!({}),
                })
                .await
                .unwrap();
        }

        // Launch 2: one feature has been turned off. The backlog lands in the
        // projection that is still registered, and only its bookmark advances.
        counting_only().init_all().await.unwrap();
        assert_eq!(counting.load(Ordering::SeqCst), 3);
        assert_eq!(flaky.load(Ordering::SeqCst), 0, "an off feature projected");

        // Launch 3: nothing new happened, so nothing should replay. This is the
        // assertion that fails without the registered-name filter.
        counting_only().init_all().await.unwrap();
        assert_eq!(
            counting.load(Ordering::SeqCst),
            3,
            "the frozen watermark of a de-registered projection forced a replay"
        );

        // Launch 4: the feature is switched back on. Its stale mark re-enters the
        // min, so the events it missed replay and its state reconstructs.
        both().init_all().await.unwrap();
        assert_eq!(
            flaky.load(Ordering::SeqCst),
            3,
            "re-enabling a feature did not replay the history it missed"
        );
        // The already-current projection is not handed them again: replaying history through
        // every neighbour is what made a new projection cost a phone minutes.
        assert_eq!(
            counting.load(Ordering::SeqCst),
            3,
            "a caught-up projection replayed history another one needed"
        );
    }

    /// Bumping `version()` must actually rebuild. It used to be write-only —
    /// recorded and never compared — so a bump did nothing and rows produced by
    /// superseded logic survived indefinitely.
    #[tokio::test]
    async fn a_version_bump_triggers_a_rebuild() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let counter = Arc::new(AtomicU32::new(0));

        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(VersionedProjection {
                applied: counter.clone(),
                version: 1,
            })],
        );
        runner.init_all().await.unwrap();

        let stored = store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({}),
            })
            .await
            .unwrap();
        runner.apply_events(&[stored]).await.unwrap();
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        // Same version again: no rebuild, no replay.
        let same = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(VersionedProjection {
                applied: counter.clone(),
                version: 1,
            })],
        );
        same.init_all().await.unwrap();
        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "unchanged version rebuilt anyway"
        );

        // Bumped version: full replay.
        let bumped = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(VersionedProjection {
                applied: counter.clone(),
                version: 2,
            })],
        );
        bumped.init_all().await.unwrap();
        assert_eq!(
            counter.load(Ordering::SeqCst),
            2,
            "a version bump did not replay the event log"
        );
    }

    #[tokio::test]
    async fn init_all_creates_version_table() {
        let db = test_db().await;
        let counter = Arc::new(AtomicU32::new(0));

        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(CountingProjection {
                applied: counter.clone(),
            })],
        );

        runner.init_all().await.unwrap();

        // Check version record exists
        let mut resp = db
            .query("SELECT * FROM projection_versions WHERE name = 'counting'")
            .await
            .unwrap();
        let name: Option<String> = resp.take("name").unwrap();
        assert_eq!(name.as_deref(), Some("counting"));
    }

    #[tokio::test]
    async fn apply_events_runs_projections() {
        let db = test_db().await;
        let counter = Arc::new(AtomicU32::new(0));

        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(CountingProjection {
                applied: counter.clone(),
            })],
        );

        runner.init_all().await.unwrap();

        let events = vec![
            Event {
                id: "e1".into(),
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({}),
                received_at: None,
            },
            Event {
                id: "e2".into(),
                event_type: "note_updated".into(),
                aggregate_id: "n1".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({}),
                received_at: None,
            },
        ];

        runner.apply_events(&events).await.unwrap();
        assert_eq!(counter.load(Ordering::SeqCst), 2);

        // Verify last_event_id points to the final event
        let mut resp = db
            .query("SELECT last_event_id FROM projection_versions WHERE name = 'counting'")
            .await
            .unwrap();
        let last_id: Option<String> = resp.take("last_event_id").unwrap();
        assert_eq!(last_id.as_deref(), Some("e2"));
    }

    #[tokio::test]
    async fn resilient_apply_skips_bad_event_and_continues() {
        let db = test_db().await;
        let applied = Arc::new(AtomicU32::new(0));
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![Box::new(FlakyProjection {
                applied: applied.clone(),
            })],
        );
        runner.init_all().await.unwrap();

        // Middle event errors; the two good ones on either side must still apply.
        let events = vec![
            ev("g1", "note_created"),
            ev("bad", "boom"),
            ev("g2", "note_updated"),
        ];
        let failed = runner.apply_events_resilient(&events).await;

        assert_eq!(failed, 1, "one event should fail");
        assert_eq!(
            applied.load(Ordering::SeqCst),
            2,
            "both good events apply despite the bad one"
        );

        // last_event_id parks on the last *successfully* applied event, not the failing tail-1.
        let mut resp = db
            .query("SELECT last_event_id FROM projection_versions WHERE name = 'flaky'")
            .await
            .unwrap();
        let last_id: Option<String> = resp.take("last_event_id").unwrap();
        assert_eq!(last_id.as_deref(), Some("g2"));
    }

    /// Stands in for `budget`: one row per transaction in `fake_budget`, so a test
    /// can see whether rows outlived the events they came from.
    struct FakeBudget {
        clears: Arc<AtomicU32>,
    }

    #[async_trait]
    impl Projection for FakeBudget {
        fn name(&self) -> &str {
            crate::events::BudgetProjection::NAME
        }

        fn version(&self) -> u32 {
            1
        }

        async fn apply(&self, event: &Event, db: &Database) -> Result<(), EventError> {
            if event.event_type == "transaction_recorded" {
                db.query("UPSERT type::record('fake_budget', $id) SET seen = true")
                    .bind(("id", event.aggregate_id.clone()))
                    .await?
                    .check()?;
            }
            Ok(())
        }

        async fn init_schema(&self, db: &Database) -> Result<(), EventError> {
            db.query("DEFINE TABLE IF NOT EXISTS fake_budget SCHEMALESS")
                .await?
                .check()?;
            Ok(())
        }

        async fn clear_tables(&self, db: &Database) -> Result<(), EventError> {
            self.clears.fetch_add(1, Ordering::SeqCst);
            db.query("DELETE fake_budget").await?.check()?;
            Ok(())
        }
    }

    fn budget_on(db: &Database, clears: &Arc<AtomicU32>) -> ProjectionRunner {
        let fake: Box<dyn Projection> = Box::new(FakeBudget {
            clears: clears.clone(),
        });
        ProjectionRunner::new(db.clone(), vec![fake])
    }

    async fn fake_rows(db: &Database) -> usize {
        let mut resp = db.query("SELECT VALUE id FROM fake_budget").await.unwrap();
        let ids: Vec<surrealdb::types::RecordId> = resp.take(0).unwrap();
        ids.len()
    }

    fn new_event(event_type: &str, aggregate: &str, payload: serde_json::Value) -> NewEvent {
        NewEvent {
            id: None,
            event_type: event_type.into(),
            aggregate_id: aggregate.into(),
            timestamp: Utc::now(),
            device_id: "d".into(),
            payload,
        }
    }

    /// A finance wipe as the server writes it.
    async fn pull_finance_wipe(store: &SurrealEventStore) {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let at = Utc::now();
        store
            .purge_features_before(&[crate::config::Feature::Finances], Some(at))
            .await
            .unwrap();
        store
            .append(new_event(
                "data_wiped",
                "w1",
                serde_json::json!({
                    "initiated_at": at.to_rfc3339(),
                    "device_id": "server",
                    "features": ["finances"],
                }),
            ))
            .await
            .unwrap();
    }

    /// A wipe pulled while finances was off left `budget`'s
    /// rows behind, and turning finances on showed them. Registered again, it must
    /// be rebuilt from the log, once.
    #[tokio::test]
    async fn a_wipe_pulled_while_a_projection_was_off_rebuilds_it_when_it_returns() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let clears = Arc::new(AtomicU32::new(0));

        let on = budget_on(&db, &clears);
        on.init_all().await.unwrap();
        let tx = store
            .append(new_event(
                "transaction_recorded",
                "t1",
                serde_json::json!({}),
            ))
            .await
            .unwrap();
        on.apply_events(&[tx]).await.unwrap();
        assert_eq!(fake_rows(&db).await, 1);

        // Finances off: the puller's rebuild covers what is registered, which is nothing.
        pull_finance_wipe(&store).await;
        let off = ProjectionRunner::new(db.clone(), vec![]);
        off.init_all().await.unwrap();
        off.rebuild().await.unwrap();
        assert_eq!(
            fake_rows(&db).await,
            1,
            "precondition: rows outlived their events"
        );

        let before = clears.load(Ordering::SeqCst);
        budget_on(&db, &clears).init_all().await.unwrap();
        assert_eq!(
            fake_rows(&db).await,
            0,
            "rebuilt from a log with no transactions"
        );
        assert_eq!(clears.load(Ordering::SeqCst), before + 1);

        budget_on(&db, &clears).init_all().await.unwrap();
        assert_eq!(clears.load(Ordering::SeqCst), before + 1, "and only once");
    }

    #[tokio::test]
    async fn a_projection_rebuilt_by_the_wipe_is_not_rebuilt_again() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let clears = Arc::new(AtomicU32::new(0));

        let on = budget_on(&db, &clears);
        on.init_all().await.unwrap();
        pull_finance_wipe(&store).await;
        on.rebuild().await.unwrap();

        let before = clears.load(Ordering::SeqCst);
        budget_on(&db, &clears).init_all().await.unwrap();
        assert_eq!(
            clears.load(Ordering::SeqCst),
            before,
            "already clean after the wipe"
        );
    }

    /// Stands in for any projection a cold agent registers only after its pull.
    struct FakeNotes;

    #[async_trait]
    impl Projection for FakeNotes {
        fn name(&self) -> &str {
            "fake_notes"
        }

        fn version(&self) -> u32 {
            1
        }

        async fn apply(&self, event: &Event, db: &Database) -> Result<(), EventError> {
            if event.event_type == "generic_note_created" {
                db.query("UPSERT type::record('fake_notes', $id) SET seen = true")
                    .bind(("id", event.aggregate_id.clone()))
                    .await?
                    .check()?;
            }
            Ok(())
        }

        async fn init_schema(&self, db: &Database) -> Result<(), EventError> {
            db.query("DEFINE TABLE IF NOT EXISTS fake_notes SCHEMALESS")
                .await?
                .check()?;
            Ok(())
        }

        async fn clear_tables(&self, db: &Database) -> Result<(), EventError> {
            db.query("DELETE fake_notes").await?.check()?;
            Ok(())
        }
    }

    /// The live agent, 2026-11-11: it pulled a log holding a finance wipe, then
    /// registered its projections. Rebuilding the wipe-stale `budget` returned
    /// before the catch-up, so every other new projection stayed empty.
    #[tokio::test]
    async fn a_cold_start_with_a_wipe_in_the_log_still_fills_new_projections() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let clears = Arc::new(AtomicU32::new(0));
        store
            .append(new_event(
                "generic_note_created",
                "n1",
                serde_json::json!({}),
            ))
            .await
            .unwrap();
        pull_finance_wipe(&store).await;

        let budget: Box<dyn Projection> = Box::new(FakeBudget {
            clears: clears.clone(),
        });
        let runner = ProjectionRunner::new(db.clone(), vec![budget, Box::new(FakeNotes)]);
        runner.init_all().await.unwrap();

        assert_eq!(
            clears.load(Ordering::SeqCst),
            1,
            "budget rebuilt for the wipe"
        );
        let mut resp = db.query("SELECT VALUE id FROM fake_notes").await.unwrap();
        let notes: Vec<surrealdb::types::RecordId> = resp.take(0).unwrap();
        assert_eq!(
            notes.len(),
            1,
            "the note was replayed into the new projection"
        );
    }

    async fn index_names(db: &Database, table: &str) -> Vec<String> {
        let mut resp = db.query(format!("INFO FOR TABLE {table}")).await.unwrap();
        let info: Option<surrealdb::types::Value> = resp.take(0).unwrap();
        let info = info.unwrap().into_json_value();
        let mut names: Vec<String> = info["indexes"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    fn fts(names: Vec<String>) -> Vec<String> {
        names.into_iter().filter(|n| n.contains("fts")).collect()
    }

    fn indexed_projections() -> Vec<Box<dyn Projection>> {
        vec![
            Box::new(crate::events::NotesProjection),
            Box::new(crate::events::BudgetProjection),
        ]
    }

    #[tokio::test]
    async fn each_host_keeps_only_the_search_indexes_it_queries() {
        for (keep, journal, ledger) in [
            (SearchIndexes::None, false, false),
            (SearchIndexes::Ledger, false, true),
            (SearchIndexes::All, true, true),
        ] {
            let db = test_db().await;
            let runner =
                ProjectionRunner::new(db.clone(), indexed_projections()).with_search_indexes(keep);
            runner.init_all().await.unwrap();
            assert_eq!(
                !fts(index_names(&db, "journal_entries").await).is_empty(),
                journal,
                "{keep:?}: journal index"
            );
            assert_eq!(
                fts(index_names(&db, "transactions").await),
                if ledger {
                    vec!["transactions_description_fts".to_string()]
                } else {
                    vec![]
                },
                "{keep:?}: transactions index"
            );
        }
    }

    /// The upgrade path: a store built when every host kept every index sheds the ones
    /// this host never queries, and keeps the rest of its schema.
    #[tokio::test]
    async fn an_existing_store_sheds_the_indexes_its_host_never_queries() {
        let db = test_db().await;
        for proj in indexed_projections() {
            init_with_search(proj.as_ref(), &db).await.unwrap();
        }
        assert!(!fts(index_names(&db, "generic_notes").await).is_empty());

        ProjectionRunner::new(db.clone(), indexed_projections())
            .with_search_indexes(SearchIndexes::None)
            .init_all()
            .await
            .unwrap();

        assert!(fts(index_names(&db, "journal_entries").await).is_empty());
        assert!(fts(index_names(&db, "generic_notes").await).is_empty());
        assert!(fts(index_names(&db, "transactions").await).is_empty());
        assert_eq!(
            index_names(&db, "journal_entries").await,
            vec!["idx_journal_id".to_string()],
            "the unique journal index is schema, not search, and stays"
        );
    }
}
