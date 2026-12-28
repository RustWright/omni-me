use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use surrealdb::types::{SurrealValue, Value as DbValue};

use super::types::{
    AssistantAnswerGivenPayload, AssistantProposalMadePayload, AssistantQuestionAskedPayload,
    BeliefRecordedPayload, BeliefSupersededPayload, ConfigSetPayload, DocumentArchivedPayload,
    DocumentFieldsExtractedPayload, DocumentPurgedPayload, DocumentRetentionSetPayload,
    DocumentTextTranscribedPayload, EventType, FeedbackCapturedPayload, RecordTypeDeclaredPayload,
    TransactionRecordedPayload,
};
use crate::config::Feature;
use crate::db::Database;

/// Error type for event store and projection operations.
#[derive(Debug, thiserror::Error)]
pub enum EventError {
    #[error("database error: {0}")]
    Db(#[from] surrealdb::Error),
    #[error("event validation error: {0}")]
    Validation(String),
    #[error(
        "a scoped wipe cannot take {feature:?}: its events name blob files, and deleting them \
         orphans the bytes. Use the document purge, which refcounts them."
    )]
    WipeRefused { feature: Feature },
}

/// A persisted event with a generated ID.
///
/// Two clocks: `timestamp`, the author's, for display and ordering, travelling unchanged;
/// `received_at`, stamped locally at insert and never taken from the wire. Sync cursors key on
/// `received_at`, or an offline device's backlog is silently never delivered.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub event_type: String,
    pub aggregate_id: String,
    pub timestamp: DateTime<Utc>,
    pub device_id: String,
    pub payload: serde_json::Value,
    /// Local storage time on whichever node loaded this row. Not sent over the
    /// wire (each node stamps its own), and `None` only for rows read before
    /// the backfill in `db::init_schema` has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received_at: Option<DateTime<Utc>>,
}

impl Event {
    /// The payload as `T`, or `None` with a warning naming `what` kind of event this build
    /// cannot read. A projection skips such an event: a newer build's event must not stop every
    /// later one from applying.
    pub fn payload_as<T: serde::de::DeserializeOwned>(&self, what: &str) -> Option<T> {
        match serde_json::from_value(self.payload.clone()) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(event_id = %self.id, kind = %self.event_type, error = %e,
                    "skipping a {what} event this build cannot read");
                None
            }
        }
    }
}

/// Authoring time for a value a device fills in by default rather than by choice. Every
/// last-write-wins guard compares authoring time, so a default dated here loses to any real
/// write, whichever device or order it arrives from.
pub const DEFAULT_AUTHORED_AT: DateTime<Utc> = DateTime::UNIX_EPOCH;

/// An event to be appended — supply an ID to preserve it, or leave as None to auto-generate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewEvent {
    #[serde(default)]
    pub id: Option<String>,
    pub event_type: String,
    pub aggregate_id: String,
    pub timestamp: DateTime<Utc>,
    pub device_id: String,
    pub payload: serde_json::Value,
}

/// Reconstruct a `NewEvent` from an existing `Event`. Used by sync paths that
/// re-append received events into a local store (preserving the server-assigned
/// id) and by the push path that re-wraps locally-stored events for transit.
impl From<&Event> for NewEvent {
    fn from(event: &Event) -> Self {
        NewEvent {
            id: Some(event.id.clone()),
            event_type: event.event_type.clone(),
            aggregate_id: event.aggregate_id.clone(),
            timestamp: event.timestamp,
            device_id: event.device_id.clone(),
            payload: event.payload.clone(),
        }
    }
}

/// Canonical envelope factories. These are the single place the grammar-bearing
/// *create* events are shaped: the `aggregate_id` is derived from the
/// payload's own identity field (never hand-typed alongside it), the `event_type`
/// is fixed, and the timestamp is stamped now — so a call site can't diverge the
/// record key from the payload id (the journal-blank/date-key bug) or forget a
/// field. `device_id` is the one knob the caller supplies (the installation's
/// bound id); the sync orphan self-check backstops a wrong value.
impl NewEvent {
    /// Envelope for a `TransactionRecorded` event. `aggregate_id == payload.txn_id`
    /// structurally. Build `payload` via [`TransactionRecordedPayload::new`].
    pub fn transaction_recorded(
        device_id: impl Into<String>,
        payload: &TransactionRecordedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::TransactionRecorded.to_string(),
            aggregate_id: payload.txn_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `JournalEntryCreated` event. The journal aggregate identity
    /// IS the date: `journal_id`, the payload `date`, and `aggregate_id` are all
    /// set to `date` here, so two devices editing the same day converge on one row
    /// (minting a ULID instead was the old sync-blank bug).
    pub fn journal_created(
        device_id: impl Into<String>,
        date: &str,
        raw_text: &str,
        legacy_properties: Option<serde_json::Value>,
    ) -> NewEvent {
        let mut payload = serde_json::json!({
            "journal_id": date,
            "date": date,
            "raw_text": raw_text,
        });
        if let Some(legacy) = legacy_properties {
            payload["legacy_properties"] = legacy;
        }
        NewEvent {
            id: None,
            event_type: EventType::JournalEntryCreated.to_string(),
            aggregate_id: date.to_string(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload,
        }
    }

    /// Envelope for a `GenericNoteCreated` event. `aggregate_id == note_id` —
    /// mirrors the journal factory's discipline for the other create site shared
    /// by the notes command and the importer.
    pub fn generic_note_created(
        device_id: impl Into<String>,
        note_id: &str,
        title: &str,
        raw_text: &str,
        legacy_properties: Option<serde_json::Value>,
    ) -> NewEvent {
        let mut payload = serde_json::json!({
            "note_id": note_id,
            "title": title,
            "raw_text": raw_text,
        });
        if let Some(legacy) = legacy_properties {
            payload["legacy_properties"] = legacy;
        }
        NewEvent {
            id: None,
            event_type: EventType::GenericNoteCreated.to_string(),
            aggregate_id: note_id.to_string(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload,
        }
    }

    /// Envelope for a `FeedbackCaptured` event. `aggregate_id == payload.feedback_id`,
    /// same derivation discipline as the other create factories.
    ///
    /// Returns `Result` rather than panicking on a serialization failure, matching
    /// [`NewEvent::transaction_recorded`] — the typed-payload factories serialize a
    /// struct and so can fail in principle, while the `json!`-literal ones cannot.
    pub fn feedback_captured(
        device_id: impl Into<String>,
        payload: &FeedbackCapturedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::FeedbackCaptured.to_string(),
            aggregate_id: payload.feedback_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `ConfigSet` event. `aggregate_id` is the key's wire name,
    /// which is what makes a key's history readable via `get_by_aggregate` and
    /// what keeps two devices setting the same key on one aggregate.
    ///
    /// `value: None` clears the shared value back to the built-in default.
    pub fn config_set(
        device_id: impl Into<String>,
        key: crate::config::ConfigKey,
        value: Option<crate::config::ConfigValue>,
    ) -> Result<NewEvent, serde_json::Error> {
        let payload = ConfigSetPayload { key, value };
        Ok(NewEvent {
            id: None,
            event_type: EventType::ConfigSet.to_string(),
            aggregate_id: key.to_string(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(&payload)?,
        })
    }

    /// Declare (or redeclare) one record type's shape.
    ///
    /// The canonical way to build this event. Tests build through it rather than
    /// hand-writing JSON so a change to the payload shape breaks them instead of
    /// passing against a literal nothing in production emits.
    pub fn record_type_declared(
        device_id: impl Into<String>,
        record_type: crate::record_type::RecordType,
    ) -> Result<NewEvent, serde_json::Error> {
        let aggregate_id = record_type.name.clone();
        let payload = RecordTypeDeclaredPayload { record_type };
        Ok(NewEvent {
            id: None,
            event_type: EventType::RecordTypeDeclared.to_string(),
            aggregate_id,
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(&payload)?,
        })
    }

    /// Envelope for an `AssistantQuestionAsked` event.
    ///
    /// `aggregate_id == payload.thread_id`, not the message id — the
    /// aggregate is the conversation. Both assistant factories derive it the same
    /// way, which is what keeps a question and its answer on one aggregate and
    /// lets `get_by_aggregate` read a thread in order.
    pub fn assistant_question_asked(
        device_id: impl Into<String>,
        payload: &AssistantQuestionAskedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::AssistantQuestionAsked.to_string(),
            aggregate_id: payload.thread_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for an `AssistantAnswerGiven` event. See
    /// [`NewEvent::assistant_question_asked`] for the aggregate discipline.
    pub fn assistant_answer_given(
        device_id: impl Into<String>,
        payload: &AssistantAnswerGivenPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::AssistantAnswerGiven.to_string(),
            aggregate_id: payload.thread_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for an `AssistantProposalMade` event.
    ///
    /// `aggregate_id == payload.proposal_id`, and this deliberately breaks the
    /// two factories above. A message belongs to its conversation; a proposal is
    /// its own aggregate, so the approval inbox can fetch one by identity without
    /// reading the thread it came out of — an inbox on the phone must not depend
    /// on the user having opened that conversation.
    pub fn assistant_proposal_made(
        device_id: impl Into<String>,
        payload: &AssistantProposalMadePayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::AssistantProposalMade.to_string(),
            aggregate_id: payload.proposal_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `BeliefRecorded` event. `aggregate_id == payload.belief_id`
    /// — a belief is its own aggregate, so its record and its later supersession
    /// read back together.
    pub fn belief_recorded(
        device_id: impl Into<String>,
        payload: &BeliefRecordedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::BeliefRecorded.to_string(),
            aggregate_id: payload.belief_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `DocumentArchived` event.
    ///
    /// `aggregate_id == payload.document_id`, not the blob hash. The
    /// document is the aggregate, so its archive event and every later extraction
    /// over it read back together — and identical bytes filed twice from two
    /// sources are two aggregates, which keying on the hash would silently merge.
    pub fn document_archived(
        device_id: impl Into<String>,
        payload: &DocumentArchivedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::DocumentArchived.to_string(),
            aggregate_id: payload.document_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `DocumentFieldsExtracted` event. Same aggregate as the
    /// document it describes, per [`NewEvent::document_archived`] — which is what
    /// lets a re-extraction years later fold onto the row it belongs to.
    pub fn document_fields_extracted(
        device_id: impl Into<String>,
        payload: &DocumentFieldsExtractedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::DocumentFieldsExtracted.to_string(),
            aggregate_id: payload.document_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `DocumentTextTranscribed` event. Same aggregate again, so a
    /// model's reading folds onto the row the bytes created — which is the whole
    /// reason it is a separate event: `document_archived` is written once at
    /// ingest, and a scan filed before transcription existed has no other route
    /// to gain text.
    pub fn document_text_transcribed(
        device_id: impl Into<String>,
        payload: &DocumentTextTranscribedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::DocumentTextTranscribed.to_string(),
            aggregate_id: payload.document_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `DocumentPurged` event. Same aggregate again, so the
    /// tombstone folds onto the row it retires no matter which device wrote it.
    ///
    /// It can legitimately fold before the archive event it purges — the
    /// pull filter runs on the authoring device's clock — which is why the
    /// projection materializes a purged stub rather than updating in place.
    pub fn document_purged(
        device_id: impl Into<String>,
        payload: &DocumentPurgedPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::DocumentPurged.to_string(),
            aggregate_id: payload.document_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `DocumentRetentionSet` event. The tag is the aggregate,
    /// not a document, so one tag's rule history reads back on its own.
    pub fn document_retention_set(
        device_id: impl Into<String>,
        payload: &DocumentRetentionSetPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::DocumentRetentionSet.to_string(),
            aggregate_id: payload.tag.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Envelope for a `BeliefSuperseded` event. Same aggregate as the belief it
    /// retires, per [`NewEvent::belief_recorded`].
    pub fn belief_superseded(
        device_id: impl Into<String>,
        payload: &BeliefSupersededPayload,
    ) -> Result<NewEvent, serde_json::Error> {
        Ok(NewEvent {
            id: None,
            event_type: EventType::BeliefSuperseded.to_string(),
            aggregate_id: payload.belief_id.clone(),
            timestamp: Utc::now(),
            device_id: device_id.into(),
            payload: serde_json::to_value(payload)?,
        })
    }
}

/// Event store trait — append-only event log.
#[async_trait]
pub trait EventStore: Send + Sync {
    /// Append a new event, generating a ULID for the id.
    async fn append(&self, event: NewEvent) -> Result<Event, EventError>;

    /// Append multiple events atomically. All succeed or all fail.
    async fn append_batch(&self, events: Vec<NewEvent>) -> Result<Vec<Event>, EventError>;

    /// Get all events since a given timestamp, optionally excluding a specific device.
    async fn get_since(
        &self,
        since: DateTime<Utc>,
        exclude_device: Option<&str>,
    ) -> Result<Vec<Event>, EventError>;

    /// As [`EventStore::get_since`], but returning at most `limit` events.
    ///
    /// Only sync's pull handler wants this. A projection rebuild and the
    /// orphan audit want the whole window and would be wrong with a page of
    /// it, which is why the limit is a separate method rather than a parameter
    /// added to `get_since`.
    async fn get_since_limited(
        &self,
        since: DateTime<Utc>,
        exclude_device: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Event>, EventError>;

    /// One ordered page of the whole log, resuming strictly after `after`.
    ///
    /// Keyset paging, not offset: `after` is the previous page's last event as
    /// `(received_at, id)`. Both halves are load-bearing. `received_at` is a
    /// clock reading and two events can carry the same one, so a cursor made of
    /// the timestamp alone would skip whatever else shares it across a page
    /// boundary — silently, and only under a tie. See `page_events`.
    async fn get_page_after(
        &self,
        after: Option<(DateTime<Utc>, &str)>,
        limit: u32,
    ) -> Result<Vec<Event>, EventError>;

    /// Get events from a specific device since a given timestamp.
    async fn get_since_by_device(
        &self,
        since: DateTime<Utc>,
        device_id: &str,
    ) -> Result<Vec<Event>, EventError>;

    /// Get all events for a given aggregate, ordered by timestamp.
    async fn get_by_aggregate(&self, aggregate_id: &str) -> Result<Vec<Event>, EventError>;

    /// The most recent `limit` events authored on `device_id`, newest first.
    ///
    /// Distinct from [`EventStore::get_since_by_device`] in what it is anchored
    /// to: that one answers "everything after this point", which is the question
    /// sync asks. This answers "the last N, whenever they were", which is the
    /// question a problem report asks — there is no meaningful `since` for
    /// "what was the user doing just before this broke".
    async fn get_recent_by_device(
        &self,
        device_id: &str,
        limit: u32,
    ) -> Result<Vec<Event>, EventError>;

    /// Delete every event from the store. Used by the local data-wipe flow.
    /// Peers are unaffected; this only clears the current device's event log.
    async fn purge_all(&self) -> Result<(), EventError>;

    /// How many events of each of `types` the log holds, omitting the absent ones.
    ///
    /// For the preview half of a wipe. Per type rather than one total because a
    /// ledger wipe is checked against what the ledger holds, and "1,284 events"
    /// cannot be compared with anything a person can count.
    async fn count_by_type(&self, types: &[String]) -> Result<Vec<(String, usize)>, EventError>;

    /// Delete only the events the given features own, and report how many went.
    ///
    /// The count is the point: a wipe must be checkable against what was there. Local only; peers
    /// clear theirs on pulling `DataWiped` ([`EventStore::purge_features_before`]).
    /// `docs/src/features.md` § "Wiping one feature's data".
    async fn purge_features(&self, features: &[Feature]) -> Result<usize, EventError> {
        self.purge_features_before(features, None).await
    }

    /// [`EventStore::purge_features`], limited to events authored before `before`
    /// when given. A device applying a server's wipe uses the cutoff so its own
    /// work from after the wipe survives.
    async fn purge_features_before(
        &self,
        features: &[Feature],
        before: Option<DateTime<Utc>>,
    ) -> Result<usize, EventError>;
}

/// SurrealDB-backed event store implementation.
#[derive(Clone)]
pub struct SurrealEventStore {
    db: Database,
}

impl SurrealEventStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// One page of event ids in log order, resuming strictly after `after`: the events
    /// `device` authored when `own`, else everyone else's. What a reconcile diffs against.
    pub async fn get_id_page_after(
        &self,
        after: Option<(DateTime<Utc>, &str)>,
        device: &str,
        own: bool,
        limit: u32,
    ) -> Result<Vec<(String, DateTime<Utc>)>, EventError> {
        #[derive(SurrealValue)]
        struct IdRow {
            eid: String,
            rcv: Option<String>,
        }

        let device_clause = if own {
            "device_id = $device"
        } else {
            "device_id != $device"
        };
        let after_clause = match after {
            Some(_) => {
                "AND (received_at > type::datetime($since)
                    OR (received_at = type::datetime($since) AND meta::id(id) > $eid))"
            }
            None => "",
        };
        let query = format!(
            "SELECT meta::id(id) AS eid, <string> received_at AS rcv, received_at
             FROM events
             WHERE {device_clause} {after_clause}
             ORDER BY received_at ASC, eid ASC
             LIMIT {limit}"
        );

        let mut pending = self
            .db
            .query(query.as_str())
            .bind(("device", device.to_string()));
        if let Some((since, eid)) = after {
            pending = pending
                .bind(("since", since.to_rfc3339()))
                .bind(("eid", eid.to_string()));
        }
        let rows: Vec<IdRow> = pending.await?.take(0)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let at = r
                    .rcv
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map_or(DateTime::<Utc>::UNIX_EPOCH, |dt| dt.with_timezone(&Utc));
                (r.eid, at)
            })
            .collect())
    }

    /// The events with these ids that this store holds, in log order.
    pub async fn get_by_ids(&self, ids: &[String]) -> Result<Vec<Event>, EventError> {
        let mut response = self
            .db
            .query(
                "SELECT meta::id(id) AS eid, event_type, aggregate_id,
                        <string> timestamp AS ts, timestamp,
                        <string> received_at AS rcv, received_at,
                        device_id, payload
                 FROM events
                 WHERE meta::id(id) IN $ids
                 ORDER BY received_at ASC, eid ASC",
            )
            .bind(("ids", ids.to_vec()))
            .await?;
        let rows: Vec<EventRow> = response.take(0)?;
        rows.into_iter().map(Event::try_from).collect()
    }

    /// Every event id this store holds. A reconcile's local side: a set of a phone's whole log
    /// is a few megabytes, cheaper than one membership query per page.
    pub async fn all_ids(&self) -> Result<std::collections::HashSet<String>, EventError> {
        let mut response = self
            .db
            .query("SELECT VALUE meta::id(id) FROM events")
            .await?;
        let ids: Vec<String> = response.take(0)?;
        Ok(ids.into_iter().collect())
    }

    /// Shared body for `get_since` and `get_since_limited`.
    ///
    /// Only the two clauses that are structure — the device filter and the
    /// limit — are assembled; every other value stays bound.
    async fn get_since_inner(
        &self,
        since: DateTime<Utc>,
        exclude_device: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<Event>, EventError> {
        let since_str = since.to_rfc3339();
        let exclude = exclude_device.unwrap_or("").to_string();

        let device_clause = match exclude_device {
            Some(_) => " AND device_id != $exclude_device",
            None => "",
        };
        let limit_clause = match limit {
            Some(n) => format!(" LIMIT {n}"),
            None => String::new(),
        };

        // `received_at ASC, eid ASC` is a total order, which is what makes a
        // page resumable: the caller's next `since` is the last returned
        // `received_at` and the filter is strictly greater.
        let query = format!(
            "SELECT meta::id(id) AS eid, event_type, aggregate_id,
                    <string> timestamp AS ts, timestamp,
                    <string> received_at AS rcv, received_at,
                    device_id, payload
             FROM events
             WHERE received_at > type::datetime($since){device_clause}
             ORDER BY received_at ASC, eid ASC{limit_clause}"
        );

        let pending = self
            .db
            .query(query)
            .bind(("since", since_str))
            .bind(("exclude_device", exclude));

        let rows: Vec<EventRow> = pending.await?.take(0)?;

        rows.into_iter().map(Event::try_from).collect()
    }
}

/// The last `received_at` handed out, locked from stamping until the insert commits.
/// Every cursor reads "after the last stamp seen", so a later stamp committing first steps over
/// an earlier one for good. Why it is process-wide: `docs/src/sync.md`.
static APPEND_ORDER: tokio::sync::Mutex<DateTime<Utc>> =
    tokio::sync::Mutex::const_new(DateTime::<Utc>::UNIX_EPOCH);

/// A stamp strictly after the previous one, so no two events share it and a clock step back
/// cannot reorder them.
fn next_stamp(last: &mut DateTime<Utc>) -> DateTime<Utc> {
    let now = Utc::now();
    *last = if now > *last {
        now
    } else {
        *last + chrono::Duration::nanoseconds(1)
    };
    *last
}

fn stamp_param(at: &DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

#[async_trait]
impl EventStore for SurrealEventStore {
    async fn append(&self, event: NewEvent) -> Result<Event, EventError> {
        let id = event
            .id
            .clone()
            .unwrap_or_else(|| ulid::Ulid::new().to_string());
        let ts_str = event.timestamp.to_rfc3339();

        let mut last = APPEND_ORDER.lock().await;
        let received_at = next_stamp(&mut last);
        // INSERT IGNORE silently skips if the record already exists (idempotent for sync).
        self.db
            .query(
                "INSERT INTO events {
                    id: type::record('events', $id),
                    event_type: $event_type,
                    aggregate_id: $aggregate_id,
                    timestamp: type::datetime($timestamp),
                    device_id: $device_id,
                    payload: $payload,
                    received_at: type::datetime($received_at)
                } ON DUPLICATE KEY UPDATE id = id",
            )
            .bind(("id", id.clone()))
            .bind(("event_type", event.event_type.clone()))
            .bind(("aggregate_id", event.aggregate_id.clone()))
            .bind(("timestamp", ts_str))
            .bind(("device_id", event.device_id.clone()))
            .bind(("payload", event.payload.clone()))
            .bind(("received_at", stamp_param(&received_at)))
            .await?
            .check()?;
        drop(last);

        Ok(Event {
            id,
            event_type: event.event_type,
            aggregate_id: event.aggregate_id,
            timestamp: event.timestamp,
            device_id: event.device_id,
            payload: event.payload,
            received_at: Some(received_at),
        })
    }

    async fn append_batch(&self, events: Vec<NewEvent>) -> Result<Vec<Event>, EventError> {
        if events.is_empty() {
            return Ok(vec![]);
        }

        // Build a transactional query with unique parameter names per event
        let mut query_parts = vec!["BEGIN TRANSACTION;".to_string()];
        let mut result_events = Vec::with_capacity(events.len());

        for (i, event) in events.iter().enumerate() {
            let id = event
                .id
                .clone()
                .unwrap_or_else(|| ulid::Ulid::new().to_string());
            query_parts.push(format!(
                "INSERT INTO events {{
                    id: type::record('events', $id_{i}),
                    event_type: $event_type_{i},
                    aggregate_id: $aggregate_id_{i},
                    timestamp: type::datetime($timestamp_{i}),
                    device_id: $device_id_{i},
                    payload: $payload_{i},
                    received_at: type::datetime($received_at_{i})
                }} ON DUPLICATE KEY UPDATE id = id;"
            ));
            result_events.push(Event {
                id,
                event_type: event.event_type.clone(),
                aggregate_id: event.aggregate_id.clone(),
                timestamp: event.timestamp,
                device_id: event.device_id.clone(),
                payload: event.payload.clone(),
                received_at: None,
            });
        }

        query_parts.push("COMMIT TRANSACTION;".to_string());
        let query_str = query_parts.join("\n");

        let mut last = APPEND_ORDER.lock().await;
        let stamps: Vec<DateTime<Utc>> = result_events
            .iter()
            .map(|_| next_stamp(&mut last))
            .collect();

        let mut query = self.db.query(query_str.as_str());
        for (i, result_event) in result_events.iter().enumerate() {
            query = query
                .bind((format!("received_at_{i}"), stamp_param(&stamps[i])))
                .bind((format!("id_{i}"), result_event.id.clone()))
                .bind((format!("event_type_{i}"), result_event.event_type.clone()))
                .bind((
                    format!("aggregate_id_{i}"),
                    result_event.aggregate_id.clone(),
                ))
                .bind((
                    format!("timestamp_{i}"),
                    result_event.timestamp.to_rfc3339(),
                ))
                .bind((format!("device_id_{i}"), result_event.device_id.clone()))
                .bind((format!("payload_{i}"), events[i].payload.clone()));
        }

        // `check`, or a transaction that failed inside the database reads as stored, and a
        // pushing device advances past events nobody kept.
        query.await?.check()?;
        drop(last);

        for (event, stamp) in result_events.iter_mut().zip(stamps) {
            event.received_at = Some(stamp);
        }
        Ok(result_events)
    }

    async fn get_since(
        &self,
        since: DateTime<Utc>,
        exclude_device: Option<&str>,
    ) -> Result<Vec<Event>, EventError> {
        self.get_since_inner(since, exclude_device, None).await
    }

    async fn get_since_limited(
        &self,
        since: DateTime<Utc>,
        exclude_device: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Event>, EventError> {
        self.get_since_inner(since, exclude_device, Some(limit))
            .await
    }

    async fn get_page_after(
        &self,
        after: Option<(DateTime<Utc>, &str)>,
        limit: u32,
    ) -> Result<Vec<Event>, EventError> {
        // The tie arm is the whole reason this is not `get_since_limited`:
        // `received_at >` alone drops the rest of a shared timestamp.
        let where_clause = match after {
            Some(_) => {
                "WHERE received_at > type::datetime($since)
                    OR (received_at = type::datetime($since) AND meta::id(id) > $eid)"
            }
            None => "",
        };
        let query = format!(
            "SELECT meta::id(id) AS eid, event_type, aggregate_id,
                    <string> timestamp AS ts, timestamp,
                    <string> received_at AS rcv, received_at,
                    device_id, payload
             FROM events
             {where_clause}
             ORDER BY received_at ASC, eid ASC
             LIMIT {limit}"
        );

        let mut pending = self.db.query(query.as_str());
        if let Some((since, eid)) = after {
            pending = pending
                .bind(("since", since.to_rfc3339()))
                .bind(("eid", eid.to_string()));
        }

        let rows: Vec<EventRow> = pending.await?.take(0)?;
        rows.into_iter().map(Event::try_from).collect()
    }

    async fn get_since_by_device(
        &self,
        since: DateTime<Utc>,
        device_id: &str,
    ) -> Result<Vec<Event>, EventError> {
        let since_str = since.to_rfc3339();
        let device = device_id.to_string();

        let mut response = self
            .db
            .query(
                "SELECT meta::id(id) AS eid, event_type, aggregate_id,
                        <string> timestamp AS ts, timestamp,
                        <string> received_at AS rcv, received_at,
                        device_id, payload
                 FROM events
                 WHERE received_at > type::datetime($since) AND device_id = $device
                 ORDER BY received_at ASC, eid ASC",
            )
            .bind(("since", since_str))
            .bind(("device", device))
            .await?;

        let rows: Vec<EventRow> = response.take(0)?;

        rows.into_iter().map(Event::try_from).collect()
    }

    async fn get_by_aggregate(&self, aggregate_id: &str) -> Result<Vec<Event>, EventError> {
        let agg_id = aggregate_id.to_string();

        let mut response = self
            .db
            .query(
                "SELECT meta::id(id) AS eid, event_type, aggregate_id,
                        <string> timestamp AS ts, timestamp,
                        <string> received_at AS rcv, received_at,
                        device_id, payload
                 FROM events
                 WHERE aggregate_id = $aggregate_id
                 ORDER BY timestamp ASC, eid ASC",
            )
            .bind(("aggregate_id", agg_id))
            .await?;

        let rows: Vec<EventRow> = response.take(0)?;

        rows.into_iter().map(Event::try_from).collect()
    }

    async fn get_recent_by_device(
        &self,
        device_id: &str,
        limit: u32,
    ) -> Result<Vec<Event>, EventError> {
        let device = device_id.to_string();

        // `timestamp DESC` rather than `received_at`: this reconstructs what the
        // user did, in the order they did it, and for locally-authored events
        // `received_at` only records when the projection caught up.
        let mut response = self
            .db
            .query(format!(
                "SELECT meta::id(id) AS eid, event_type, aggregate_id,
                        <string> timestamp AS ts, timestamp,
                        <string> received_at AS rcv, received_at,
                        device_id, payload
                 FROM events
                 WHERE device_id = $device
                 ORDER BY timestamp DESC, eid DESC
                 LIMIT {limit}"
            ))
            .bind(("device", device))
            .await?;

        let rows: Vec<EventRow> = response.take(0)?;

        rows.into_iter().map(Event::try_from).collect()
    }

    async fn purge_all(&self) -> Result<(), EventError> {
        self.db.query("DELETE events").await?.check()?;
        Ok(())
    }

    async fn count_by_type(&self, types: &[String]) -> Result<Vec<(String, usize)>, EventError> {
        if types.is_empty() {
            return Ok(Vec::new());
        }
        let mut result = self
            .db
            .query(
                "SELECT event_type, count() AS n FROM events
                 WHERE event_type IN $types GROUP BY event_type",
            )
            .bind(("types", types.to_vec()))
            .await?
            .check()?;
        let rows: Vec<TypeCountRow> = result.take(0)?;
        Ok(rows.into_iter().map(|r| (r.event_type, r.n)).collect())
    }

    async fn purge_features_before(
        &self,
        features: &[Feature],
        before: Option<DateTime<Utc>>,
    ) -> Result<usize, EventError> {
        // Refused rather than documented-as-unwise. A document event names a blob
        // by hash, and the only thing that knows whether other events still point at
        // that hash is the purge path's refcount. Deleting the events here would
        // leave the files on disk with nothing referring to them — invisible, and
        // exactly the "lose track of bytes" failure the purge design exists to stop.
        if features.contains(&Feature::Documents) {
            return Err(EventError::WipeRefused {
                feature: Feature::Documents,
            });
        }

        let types: Vec<String> = EventType::owned_by(features)
            .into_iter()
            .map(|t| t.to_string())
            .collect();
        if types.is_empty() {
            return Ok(0);
        }

        // Counted before the delete rather than from the delete's own result: a
        // `DELETE` returns the rows it removed, and reading a length off that
        // means holding every removed event in memory to learn a number.
        let cutoff = match before {
            Some(_) => " AND timestamp < type::datetime($before)",
            None => "",
        };
        let before = before.map(|b| b.to_rfc3339()).unwrap_or_default();
        let mut counted = self
            .db
            .query(format!(
                "SELECT count() AS n FROM events WHERE event_type IN $types{cutoff} GROUP ALL"
            ))
            .bind(("types", types.clone()))
            .bind(("before", before.clone()))
            .await?
            .check()?;
        let n: Option<CountRow> = counted.take(0)?;
        let doomed = n.map(|r| r.n).unwrap_or(0);

        self.db
            .query(format!("DELETE events WHERE event_type IN $types{cutoff}"))
            .bind(("types", types))
            .bind(("before", before))
            .await?
            .check()?;

        // Loud, and with the feature named: this is the one operation here that
        // destroys a person's records on purpose.
        tracing::warn!(
            ?features,
            events = doomed,
            "purged the events owned by these features"
        );
        Ok(doomed)
    }
}

/// `SELECT count()` comes back as a row, not a scalar.
#[derive(Debug, SurrealValue)]
struct CountRow {
    n: usize,
}

/// One row per event type, from the grouped count.
#[derive(Debug, SurrealValue)]
struct TypeCountRow {
    event_type: String,
    n: usize,
}

/// Internal row struct for SurrealQL query deserialization.
/// Timestamp is cast to string (RFC3339 parseable), payload kept as native SurrealDB Value.
#[derive(Debug, SurrealValue)]
struct EventRow {
    eid: String,
    event_type: String,
    aggregate_id: String,
    ts: String,
    rcv: Option<String>,
    device_id: String,
    payload: DbValue,
}

impl TryFrom<EventRow> for Event {
    type Error = EventError;

    fn try_from(row: EventRow) -> Result<Self, Self::Error> {
        let timestamp = DateTime::parse_from_rfc3339(&row.ts)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| EventError::Validation(format!("invalid timestamp '{}': {e}", row.ts)))?;

        let payload = row.payload.into_json_value();

        let received_at = row.rcv.as_deref().and_then(|s| {
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|dt| dt.with_timezone(&Utc))
        });

        Ok(Event {
            id: row.eid,
            event_type: row.event_type,
            aggregate_id: row.aggregate_id,
            timestamp,
            device_id: row.device_id,
            payload,
            received_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

    #[tokio::test]
    async fn append_and_retrieve_by_aggregate() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let new_event = NewEvent {
            id: None,
            event_type: "note_created".into(),
            aggregate_id: "note-1".into(),
            timestamp: Utc::now(),
            device_id: "device-a".into(),
            payload: serde_json::json!({"raw_text": "hello", "date": "2026-03-27"}),
        };

        let event = store.append(new_event).await.unwrap();
        assert_eq!(event.event_type, "note_created");
        assert_eq!(event.aggregate_id, "note-1");
        assert!(!event.id.is_empty());

        let events = store.get_by_aggregate("note-1").await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, event.id);
        // Verify payload roundtrips
        assert_eq!(events[0].payload["raw_text"], "hello");
    }

    #[tokio::test]
    async fn get_recent_by_device_is_scoped_ordered_and_bounded() {
        // Backs the `recent_events` half of a problem report. All three
        // properties matter together: a report from this phone must not be
        // padded with the desktop's activity, must read newest-first so the
        // limit keeps the events *nearest* the failure, and must stay bounded
        // because the whole log is unbounded.
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let base = chrono::DateTime::parse_from_rfc3339("2026-05-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        for i in 0..5 {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: format!("note-{i}"),
                    timestamp: base + chrono::Duration::minutes(i),
                    device_id: "device-a".into(),
                    payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
                })
                .await
                .unwrap();
        }

        // Authored *later* than anything on device-a, so a query that ignored
        // the device filter would return this first and the assertions below
        // would fail on the very first element.
        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "other-device-note".into(),
                timestamp: base + chrono::Duration::hours(1),
                device_id: "device-b".into(),
                payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
            })
            .await
            .unwrap();

        let recent = store.get_recent_by_device("device-a", 3).await.unwrap();

        assert_eq!(recent.len(), 3, "limit is respected");
        assert!(
            recent.iter().all(|e| e.device_id == "device-a"),
            "another device's events must not appear"
        );
        // Newest first: notes 4, 3, 2 — not 0, 1, 2.
        assert_eq!(recent[0].aggregate_id, "note-4");
        assert_eq!(recent[2].aggregate_id, "note-2");
    }

    /// Drain the log with `get_page_after`, the way a rebuild does.
    async fn drain_pages(store: &SurrealEventStore, page: u32) -> Vec<String> {
        let mut cursor: Option<(DateTime<Utc>, String)> = None;
        let mut drained = Vec::new();
        loop {
            let borrowed = cursor.as_ref().map(|(at, id)| (*at, id.as_str()));
            let events = store.get_page_after(borrowed, page).await.unwrap();
            let Some(last) = events.last() else { break };
            cursor = Some((
                last.received_at.expect("received_at is stamped at append"),
                last.id.clone(),
            ));
            drained.extend(events.into_iter().map(|e| e.aggregate_id));
        }
        drained
    }

    /// The property a projection rebuild depends on: walking the log in pages
    /// sees exactly what one unbounded read sees, in the same order.
    #[tokio::test]
    async fn a_page_walk_sees_every_event_exactly_once() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let base = Utc::now();
        for i in 0..25 {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: format!("note-{i:02}"),
                    timestamp: base + chrono::Duration::seconds(i),
                    device_id: "device-a".into(),
                    payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
                })
                .await
                .unwrap();
        }

        let expected: Vec<String> = (0..25).map(|i| format!("note-{i:02}")).collect();
        assert_eq!(drain_pages(&store, 4).await, expected, "pages of 4");
        assert_eq!(drain_pages(&store, 1).await, expected, "pages of 1");
        assert_eq!(drain_pages(&store, 1000).await, expected, "one big page");
    }

    /// The case a timestamp-only cursor loses, written against rows forced to
    /// share a `received_at` rather than against whatever the clock happens to
    /// produce. `append_batch` currently spreads its stamps by a few
    /// milliseconds, so a test that trusted the clock would pass either way and
    /// prove nothing.
    #[tokio::test]
    async fn a_page_boundary_inside_one_timestamp_loses_nothing() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());

        let base = Utc::now();
        for i in 0..6 {
            store
                .append(NewEvent {
                    id: Some(format!("tied-{i:02}")),
                    event_type: "note_created".into(),
                    aggregate_id: format!("tied-{i:02}"),
                    timestamp: base,
                    device_id: "device-a".into(),
                    payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
                })
                .await
                .unwrap();
        }
        // Collapse every stamp onto one value, which is what a coarse clock
        // would have produced on its own.
        db.query("UPDATE events SET received_at = type::datetime($at)")
            .bind(("at", base.to_rfc3339()))
            .await
            .unwrap()
            .check()
            .unwrap();

        let expected: Vec<String> = (0..6).map(|i| format!("tied-{i:02}")).collect();
        // Every page size straddles the tie differently; all must agree.
        for page in [1, 2, 3, 5, 6] {
            assert_eq!(
                drain_pages(&store, page).await,
                expected,
                "page size {page} dropped part of a shared timestamp"
            );
        }

        // And the cursor the old timestamp-only walk would have used loses the
        // tie, which is what stops `get_page_after` being "simplified" back to
        // `get_since_limited`.
        let mut cursor = chrono::DateTime::parse_from_rfc3339("1970-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut by_timestamp: Vec<String> = Vec::new();
        for _ in 0..10 {
            let page = store.get_since_limited(cursor, None, 2).await.unwrap();
            let Some(next) = page.iter().filter_map(|e| e.received_at).max() else {
                break;
            };
            cursor = next;
            by_timestamp.extend(page.into_iter().map(|e| e.aggregate_id));
        }
        assert_eq!(
            by_timestamp.len(),
            2,
            "a timestamp-only cursor is expected to lose the rest of the tie"
        );
    }

    /// Reconcile's id pages (review T9): the same forced tie, with the device filter in both
    /// directions, since this query is a sibling of `get_page_after` and not shared with it.
    #[tokio::test]
    async fn an_id_page_boundary_inside_one_timestamp_loses_nothing() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let base = Utc::now();
        for i in 0..12 {
            let device = if i % 2 == 0 { "device-a" } else { "device-b" };
            store
                .append(NewEvent {
                    id: Some(format!("tied-{i:02}")),
                    event_type: "note_created".into(),
                    aggregate_id: format!("tied-{i:02}"),
                    timestamp: base,
                    device_id: device.into(),
                    payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
                })
                .await
                .unwrap();
        }
        db.query("UPDATE events SET received_at = type::datetime($at)")
            .bind(("at", base.to_rfc3339()))
            .await
            .unwrap()
            .check()
            .unwrap();

        for (own, first) in [(true, 0), (false, 1)] {
            let expected: Vec<String> = (first..12)
                .step_by(2)
                .map(|i| format!("tied-{i:02}"))
                .collect();
            for page in [1, 2, 3, 5, 6] {
                let mut cursor: Option<(DateTime<Utc>, String)> = None;
                let mut drained = Vec::new();
                loop {
                    let after = cursor.as_ref().map(|(at, id)| (*at, id.as_str()));
                    let ids = store
                        .get_id_page_after(after, "device-a", own, page)
                        .await
                        .unwrap();
                    let Some(last) = ids.last() else { break };
                    cursor = Some((last.1, last.0.clone()));
                    drained.extend(ids.into_iter().map(|(id, _)| id));
                }
                assert_eq!(drained, expected, "own={own}, page size {page}");
            }
        }
    }

    /// Paging must be lossless: draining page by page with the cursor the
    /// server hands back has to yield every event exactly once, in order.
    /// A page boundary that skipped or repeated a row would be invisible in
    /// normal use — the client just quietly never sees some history.
    #[tokio::test]
    async fn draining_in_pages_yields_every_event_exactly_once() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let base = Utc::now();
        for i in 0..25 {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: format!("note-{i:02}"),
                    timestamp: base + chrono::Duration::seconds(i),
                    device_id: "device-a".into(),
                    payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
                })
                .await
                .unwrap();
        }

        let epoch = chrono::DateTime::parse_from_rfc3339("1970-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let mut cursor = epoch;
        let mut drained: Vec<String> = Vec::new();
        for _ in 0..20 {
            let page = store.get_since_limited(cursor, None, 4).await.unwrap();
            if page.is_empty() {
                break;
            }
            assert!(page.len() <= 4, "the limit is respected");
            cursor = page.iter().filter_map(|e| e.received_at).max().unwrap();
            drained.extend(page.into_iter().map(|e| e.aggregate_id));
        }

        let expected: Vec<String> = (0..25).map(|i| format!("note-{i:02}")).collect();
        assert_eq!(drained, expected, "no gaps, no repeats, original order");

        let unpaged = store.get_since(epoch, None).await.unwrap();
        assert_eq!(
            unpaged.len(),
            drained.len(),
            "paging returns as much as one unbounded read"
        );
    }

    #[tokio::test]
    async fn get_since_keys_on_receipt_not_authorship() {
        // The cursor is this node's clock, so events stored here just now are above it however long
        // ago they were authored. Filtering on the author's clock silently lost offline backlogs.
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let cursor_before_arrival = Utc::now();

        let stale = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let recent = chrono::DateTime::parse_from_rfc3339("2026-06-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        for (agg, ts) in [("backlog", stale), ("fresh", recent)] {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: agg.into(),
                    timestamp: ts,
                    device_id: "d1".into(),
                    payload: serde_json::json!({"raw_text": agg, "date": "2026-01-01"}),
                })
                .await
                .unwrap();
        }

        let events = store.get_since(cursor_before_arrival, None).await.unwrap();
        assert_eq!(
            events.len(),
            2,
            "an event authored before the cursor but received after it must still be delivered"
        );
        assert!(
            events.iter().any(|e| e.aggregate_id == "backlog"),
            "the stale-authored event is the one the old author-clock filter dropped"
        );

        // A cursor taken after arrival returns nothing — the watermark still
        // advances, it just advances on the right clock.
        let after = events
            .iter()
            .filter_map(|e| e.received_at)
            .max()
            .expect("received_at is stamped at append");
        assert!(
            store.get_since(after, None).await.unwrap().is_empty(),
            "cursor at the high-water mark must not re-deliver"
        );
    }

    #[tokio::test]
    async fn get_since_excludes_device() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let ts = Utc::now();

        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: ts,
                device_id: "device-a".into(),
                payload: serde_json::json!({"raw_text": "from A", "date": "2026-03-27"}),
            })
            .await
            .unwrap();

        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n2".into(),
                timestamp: ts,
                device_id: "device-b".into(),
                payload: serde_json::json!({"raw_text": "from B", "date": "2026-03-27"}),
            })
            .await
            .unwrap();

        let early = ts - chrono::Duration::seconds(10);
        let events = store.get_since(early, Some("device-a")).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].device_id, "device-b");
    }

    #[tokio::test]
    async fn get_since_by_device_includes_only_target() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let ts = Utc::now();

        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: ts,
                device_id: "device-a".into(),
                payload: serde_json::json!({"raw_text": "from A", "date": "2026-03-27"}),
            })
            .await
            .unwrap();

        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n2".into(),
                timestamp: ts,
                device_id: "device-b".into(),
                payload: serde_json::json!({"raw_text": "from B", "date": "2026-03-27"}),
            })
            .await
            .unwrap();

        let early = ts - chrono::Duration::seconds(10);
        let events = store.get_since_by_device(early, "device-a").await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].device_id, "device-a");
        assert_eq!(events[0].aggregate_id, "n1");
    }

    #[tokio::test]
    async fn purge_all_removes_every_event() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);
        let ts = Utc::now();

        for i in 0..3 {
            store
                .append(NewEvent {
                    id: None,
                    event_type: "note_created".into(),
                    aggregate_id: format!("n{i}"),
                    timestamp: ts,
                    device_id: "d1".into(),
                    payload: serde_json::json!({"raw_text": i.to_string(), "date": "2026-04-20"}),
                })
                .await
                .unwrap();
        }

        let before = ts - chrono::Duration::seconds(10);
        assert_eq!(store.get_since(before, None).await.unwrap().len(), 3);

        store.purge_all().await.unwrap();

        assert_eq!(store.get_since(before, None).await.unwrap().len(), 0);
    }

    /// The separation itself, which is what the user asked to see before a real
    /// ledger wipe: finance events go, everything else stays. Not a summary
    /// claim — each survivor is named, because "it should only affect finances" is
    /// a belief until something counts the rest.
    #[tokio::test]
    async fn a_finances_purge_takes_the_ledger_and_nothing_else() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);
        let ts = Utc::now();

        // One event per neighbouring concern, plus the two finance shapes.
        let planted = [
            ("transaction_recorded", "t1"),
            ("transaction_categorized", "t1"),
            ("budget_set", "b1"),
            ("journal_entry_created", "j1"),
            ("note_created", "n1"),
            ("routine_group_created", "r1"),
            ("document_archived", "d1"),
            ("config_set", "c1"),
            ("feedback_captured", "f1"),
        ];
        for (event_type, aggregate) in planted {
            store
                .append(NewEvent {
                    id: None,
                    event_type: event_type.into(),
                    aggregate_id: aggregate.into(),
                    timestamp: ts,
                    device_id: "d1".into(),
                    payload: serde_json::json!({}),
                })
                .await
                .unwrap();
        }

        let before = ts - chrono::Duration::seconds(10);
        assert_eq!(
            store.get_since(before, None).await.unwrap().len(),
            planted.len()
        );

        let removed = store.purge_features(&[Feature::Finances]).await.unwrap();
        assert_eq!(removed, 3, "the two transaction events and the budget");

        let left: Vec<String> = store
            .get_since(before, None)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event_type)
            .collect();
        assert_eq!(left.len(), 6);
        for survivor in [
            "journal_entry_created",
            "note_created",
            "routine_group_created",
            "document_archived",
            // The two that must never be reachable by a feature wipe: the config
            // says which features are on, and the audit trail records the wipe.
            "config_set",
            "feedback_captured",
        ] {
            assert!(left.contains(&survivor.to_string()), "lost {survivor}");
        }
    }

    /// The generality has one hole, and it is closed here rather than in a
    /// comment: a document event names a blob, and only the purge path's refcount
    /// knows whether anything else still points at it.
    #[tokio::test]
    async fn a_scoped_wipe_refuses_to_take_documents() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);
        let ts = Utc::now();
        store
            .append(NewEvent {
                id: None,
                event_type: "document_archived".into(),
                aggregate_id: "d1".into(),
                timestamp: ts,
                device_id: "d1".into(),
                payload: serde_json::json!({}),
            })
            .await
            .unwrap();

        let err = store
            .purge_features(&[Feature::Documents])
            .await
            .unwrap_err();
        assert!(matches!(err, EventError::WipeRefused { .. }), "{err}");
        // And refused as a set member, not only alone — a finances wipe must not
        // become a document wipe by having one added to the list.
        assert!(
            store
                .purge_features(&[Feature::Finances, Feature::Documents])
                .await
                .is_err()
        );
        // Nothing was taken on the way to refusing.
        let before = ts - chrono::Duration::seconds(10);
        assert_eq!(store.get_since(before, None).await.unwrap().len(), 1);
    }

    /// A wipe that reports nothing cannot be checked against what was there.
    #[tokio::test]
    async fn a_purge_of_a_feature_with_no_events_reports_zero_rather_than_failing() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);
        store
            .append(NewEvent {
                id: None,
                event_type: "note_created".into(),
                aggregate_id: "n1".into(),
                timestamp: Utc::now(),
                device_id: "d1".into(),
                payload: serde_json::json!({"raw_text": "x", "date": "2026-04-20"}),
            })
            .await
            .unwrap();

        assert_eq!(store.purge_features(&[Feature::Finances]).await.unwrap(), 0);
        assert_eq!(store.purge_features(&[]).await.unwrap(), 0);
    }

    /// The boundary the ledger wipe actually has to reckon with. A committed
    /// auto-import batch is the *second author* of a transaction, so a finances
    /// wipe claims the transaction and leaves the batch — and the batch is what
    /// carries the dedup key that would suppress re-importing the same statement.
    #[tokio::test]
    async fn a_finances_purge_leaves_the_auto_import_batch_that_proposed_it() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);
        let ts = Utc::now();
        for event_type in ["transaction_recorded", "auto_import_batch_committed"] {
            store
                .append(NewEvent {
                    id: None,
                    event_type: event_type.into(),
                    aggregate_id: "a1".into(),
                    timestamp: ts,
                    device_id: "d1".into(),
                    payload: serde_json::json!({}),
                })
                .await
                .unwrap();
        }
        let before = ts - chrono::Duration::seconds(10);

        assert_eq!(
            store.purge_features(&[Feature::Finances]).await.unwrap(),
            1,
            "the transaction is claimed by finances even though auto-import wrote it"
        );
        let left = store.get_since(before, None).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].event_type, "auto_import_batch_committed");

        // Which is why a re-import needs both features named, and the API makes
        // that the caller's explicit choice rather than a hidden widening.
        assert_eq!(
            store
                .purge_features(&[Feature::Finances, Feature::AutoImport])
                .await
                .unwrap(),
            1
        );
        assert_eq!(store.get_since(before, None).await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn append_is_idempotent_on_duplicate_id() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db);

        let fixed_id = "01JKABCDEFGHJKLMNPQRSTVWXZ".to_string();
        let ts = Utc::now();

        store
            .append(NewEvent {
                id: Some(fixed_id.clone()),
                event_type: "note_created".into(),
                aggregate_id: "note-dup".into(),
                timestamp: ts,
                device_id: "device-a".into(),
                payload: serde_json::json!({"raw_text": "original", "date": "2026-04-18"}),
            })
            .await
            .unwrap();

        // Same id, different payload. ON DUPLICATE KEY UPDATE must no-op this.
        // This is what makes sync pulls safe to re-apply across devices.
        store
            .append(NewEvent {
                id: Some(fixed_id.clone()),
                event_type: "note_created".into(),
                aggregate_id: "note-dup".into(),
                timestamp: ts,
                device_id: "device-a".into(),
                payload: serde_json::json!({"raw_text": "tampered", "date": "2026-04-18"}),
            })
            .await
            .unwrap();

        let events = store.get_by_aggregate("note-dup").await.unwrap();
        assert_eq!(events.len(), 1, "duplicate ID must not create a second row");
        assert_eq!(events[0].id, fixed_id);
        assert_eq!(
            events[0].payload["raw_text"], "original",
            "original payload must be preserved — duplicate must NOT overwrite"
        );
    }

    // --- canonical envelope factories (durability guardrail 2) ---

    #[test]
    fn transaction_recorded_derives_aggregate_from_txn_id() {
        use crate::events::{Posting, TransactionRecordedPayload};
        let payload = TransactionRecordedPayload::new(
            "import-abc123-1".into(),
            chrono::NaiveDate::from_ymd_opt(2026, 1, 4).unwrap(),
            "Coffee".into(),
            vec![Posting {
                account: "Expenses:Coffee".into(),
                commodity: "CAD".into(),
                amount: rust_decimal::Decimal::new(525, 2),
                fx_rate: None,
                tags: vec![],
            }],
        );
        let ev = NewEvent::transaction_recorded("device-x", &payload).unwrap();
        assert_eq!(ev.event_type, "transaction_recorded");
        assert_eq!(ev.device_id, "device-x");
        // The record key and the payload id can never diverge — same source.
        assert_eq!(ev.aggregate_id, "import-abc123-1");
        assert_eq!(ev.payload["txn_id"], "import-abc123-1");
        assert!(ev.id.is_none());
    }

    #[test]
    fn journal_created_keys_everything_on_the_date() {
        let ev = NewEvent::journal_created("device-x", "2026-04-19", "hello", None);
        assert_eq!(ev.event_type, "journal_entry_created");
        // journal_id == payload date == aggregate_id — the ULID-vs-date drift is
        // structurally impossible.
        assert_eq!(ev.aggregate_id, "2026-04-19");
        assert_eq!(ev.payload["journal_id"], "2026-04-19");
        assert_eq!(ev.payload["date"], "2026-04-19");
        assert_eq!(ev.payload["raw_text"], "hello");
        assert!(ev.payload.get("legacy_properties").is_none());
    }

    #[test]
    fn journal_created_threads_legacy_properties() {
        let legacy = serde_json::json!({ "mood": "good" });
        let ev = NewEvent::journal_created("d", "2026-04-19", "x", Some(legacy.clone()));
        assert_eq!(ev.payload["legacy_properties"], legacy);
    }

    #[test]
    fn generic_note_created_keys_on_note_id() {
        let ev = NewEvent::generic_note_created("d", "note-1", "Title", "body", None);
        assert_eq!(ev.event_type, "generic_note_created");
        assert_eq!(ev.aggregate_id, "note-1");
        assert_eq!(ev.payload["note_id"], "note-1");
        assert_eq!(ev.payload["title"], "Title");
    }

    #[test]
    fn a_stamp_never_repeats_or_goes_back_even_when_the_clock_does() {
        // A `last` ahead of the clock is what a step back looks like from here.
        let mut last = Utc::now() + chrono::Duration::seconds(60);
        let ahead = last;
        let first = next_stamp(&mut last);
        let second = next_stamp(&mut last);
        assert!(first > ahead && second > first);
    }

    /// Several devices push while one pulls the way `/sync/pull` does: cursor = the highest
    /// `received_at` returned. Every event must reach the puller; a long batch committing after a
    /// later-stamped one used to be stepped over.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cursor_walk_during_concurrent_appends_misses_nothing() {
        let db = test_db().await;
        let store = SurrealEventStore::new(db.clone());
        let note = |id: String| NewEvent {
            id: Some(id.clone()),
            event_type: "note_created".into(),
            aggregate_id: id,
            timestamp: Utc::now(),
            device_id: "writer".into(),
            payload: serde_json::json!({"raw_text": "x", "date": "2026-05-01"}),
        };

        let writers: Vec<_> = (0..4)
            .map(|w| {
                let store = SurrealEventStore::new(db.clone());
                tokio::spawn(async move {
                    for round in 0..6 {
                        let size = if round % 2 == 0 { 50 } else { 1 };
                        let batch = (0..size)
                            .map(|i| note(format!("w{w}-r{round}-{i}")))
                            .collect();
                        store.append_batch(batch).await.unwrap();
                    }
                })
            })
            .collect();

        let mut seen = std::collections::HashSet::new();
        let mut cursor = DateTime::<Utc>::UNIX_EPOCH;
        loop {
            // Checked before the read, so the final pass starts after every writer committed.
            let finished = writers.iter().all(|w| w.is_finished());
            let page = store.get_since_limited(cursor, None, 10_000).await.unwrap();
            if let Some(max) = page.iter().filter_map(|e| e.received_at).max() {
                cursor = max;
            }
            seen.extend(page.into_iter().map(|e| e.id));
            if finished {
                break;
            }
        }
        for w in writers {
            w.await.unwrap();
        }

        let total = store
            .get_since(DateTime::<Utc>::UNIX_EPOCH, None)
            .await
            .unwrap();
        assert_eq!(total.len(), 4 * (3 * 50 + 3));
        let missed: Vec<_> = total.iter().filter(|e| !seen.contains(&e.id)).collect();
        assert!(
            missed.is_empty(),
            "the cursor stepped over {} events",
            missed.len()
        );
    }
}
