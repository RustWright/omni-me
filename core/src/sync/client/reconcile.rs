//! Recovering events a sync cursor stepped over, in both directions: `docs/src/sync.md`.

use std::collections::HashSet;

use super::{
    EventsRequest, EventsResponse, IdsRequest, IdsResponse, LogPosition, SyncClient, SyncError,
};
use crate::db::Database;
use crate::events::{Event, EventStore, SurrealEventStore};

/// The reconcile pass this build runs once. Bump it to make every device reconcile again.
pub const RECONCILE_PASS: i64 = 1;

/// Events per `/sync/events` request, the server's bound.
const FETCH_CHUNK: usize = 500;

/// What one reconcile moved.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileOutcome {
    /// Events the server held that this device lacked, now stored here.
    pub fetched: usize,
    /// Events this device authored that the server lacked, now pushed.
    pub pushed: usize,
    /// Local events a fetched server wipe removed.
    pub wiped: usize,
}

impl ReconcileOutcome {
    /// Fetched events are older than what the projections already folded. Folds settle by edit
    /// time whatever the order (`docs/src/sync.md` § "Edit-time order"), so the rebuild is a
    /// belt over them; a wipe among the fetched events still needs it.
    pub fn needs_rebuild(&self) -> bool {
        self.fetched > 0 || self.wiped > 0
    }
}

fn local(e: impl std::fmt::Display) -> SyncError {
    SyncError::Local(e.to_string())
}

impl SyncClient {
    /// Diff this device's log against the server's both ways, and move what is missing.
    /// The caller rebuilds when [`ReconcileOutcome::needs_rebuild`] says so.
    pub async fn reconcile(&self, db: &Database) -> Result<ReconcileOutcome, SyncError> {
        // Shares the pull lock: both store server events, and in log order.
        let _in_flight = self.pull_lock.lock().await;
        let store = SurrealEventStore::new(db.clone());
        let held = store.all_ids().await.map_err(local)?;
        let mut outcome = ReconcileOutcome::default();

        let missing: Vec<String> = self
            .server_ids(false)
            .await?
            .into_iter()
            .filter(|id| !held.contains(id))
            .collect();
        if !missing.is_empty() {
            // Before the first store: a kill after it would leave a later pass finding nothing
            // missing, and the events never folded in order.
            crate::events::ProjectionRunner::mark_rebuild_owed(db)
                .await
                .map_err(local)?;
        }
        for chunk in missing.chunks(FETCH_CHUNK) {
            for event in self.fetch_events(chunk).await? {
                let (_, removed) = self.store_remote(&store, db, &event).await?;
                outcome.fetched += 1;
                outcome.wiped += removed;
            }
        }

        let on_server: HashSet<String> = self.server_ids(true).await?.into_iter().collect();
        let unsent: Vec<Event> = store
            .get_since_by_device(chrono::DateTime::UNIX_EPOCH, &self.device_id)
            .await
            .map_err(local)?
            .into_iter()
            .filter(|e| !on_server.contains(&e.id))
            .collect();
        if !unsent.is_empty() {
            outcome.pushed = self.push_events(&unsent).await?.pushed.min(unsent.len());
        }

        Ok(outcome)
    }

    /// The last reconcile pass this device completed, 0 if none.
    pub async fn reconciled_pass(&self, db: &Database) -> Result<i64, SyncError> {
        let mut resp = db
            .query("SELECT VALUE reconciled FROM sync_state WHERE device_id = $device_id")
            .bind(("device_id", self.device_id.clone()))
            .await
            .map_err(local)?;
        let passes: Vec<Option<i64>> = resp.take(0).map_err(local)?;
        Ok(passes.into_iter().flatten().max().unwrap_or(0))
    }

    /// Record that `pass` completed. The pull cursor is a required field, so a row this creates
    /// starts it at the epoch, as `update_push_watermark` does.
    pub async fn mark_reconciled(&self, db: &Database, pass: i64) -> Result<(), SyncError> {
        db.query(
            "UPSERT sync_state SET
                device_id = $device_id,
                last_sync_timestamp = last_sync_timestamp ?? type::datetime('1970-01-01T00:00:00Z'),
                reconciled = $pass
             WHERE device_id = $device_id",
        )
        .bind(("device_id", self.device_id.clone()))
        .bind(("pass", pass))
        .await
        .and_then(|resp| resp.check())
        .map_err(local)?;
        Ok(())
    }

    /// Every id the server lists on one side, in log order.
    async fn server_ids(&self, own: bool) -> Result<Vec<String>, SyncError> {
        let mut ids = Vec::new();
        let mut after: Option<LogPosition> = None;
        loop {
            let body = IdsRequest {
                device_id: self.device_id.clone(),
                own,
                after: after.take(),
            };
            let page: IdsResponse = self.post_json("/sync/ids", &body).await?;
            ids.extend(page.ids);
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(ids),
            }
        }
    }

    async fn fetch_events(&self, ids: &[String]) -> Result<Vec<Event>, SyncError> {
        let body = EventsRequest { ids: ids.to_vec() };
        let resp: EventsResponse = self.post_json("/sync/events", &body).await?;
        Ok(resp.events)
    }

    async fn post_json<B: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<R, SyncError> {
        let resp = self
            .http
            .post(format!("{}{path}", self.server_url))
            .json(body)
            .send()
            .await
            .map_err(|e| SyncError::Network(e.to_string()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(SyncError::Server(format!(
                "{path} failed ({status}): {text}"
            )));
        }
        resp.json::<R>()
            .await
            .map_err(|e| SyncError::Network(format!("failed to parse {path} response: {e}")))
    }
}
