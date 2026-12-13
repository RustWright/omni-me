// Integration tests for SyncClient — exercises the client-side orchestration:
// get_last_sync_timestamp, pull + apply, update_timestamp, get_since_by_device, push.
// Complements sync_integration.rs (which hits the server endpoints directly).

mod common;

use chrono::{DateTime, Utc};
use omni_me_core::events::{EventStore, NewEvent, SurrealEventStore};
use omni_me_core::sync::{PullRequest, PullResponse, PushRequest, SyncClient};

use common::{device_db, start_server};

fn sample_event(device_id: &str, aggregate_id: &str) -> NewEvent {
    NewEvent {
        id: None,
        event_type: "journal_entry_created".into(),
        aggregate_id: aggregate_id.into(),
        timestamp: Utc::now(),
        device_id: device_id.into(),
        payload: serde_json::json!({
            "journal_id": aggregate_id,
            "date": "2026-04-18",
            "raw_text": "sync client test"
        }),
    }
}

/// Basic push flow: SyncClient::sync() should push local events to the server
/// and report accurate pulled/pushed counts.
#[tokio::test]
async fn sync_pushes_local_events_and_reports_counts() {
    let (url, _h) = start_server().await;
    let local = device_db().await;
    let store = SurrealEventStore::new(local.clone());

    store
        .append(sample_event("device-a", "note-1"))
        .await
        .unwrap();
    store
        .append(sample_event("device-a", "note-2"))
        .await
        .unwrap();

    let client = SyncClient::new(url, "device-a".into());
    let result = client.sync(&local).await.unwrap();

    assert_eq!(result.pulled, 0, "empty server has nothing to pull");
    assert_eq!(result.pushed, 2, "both local events should be pushed");
}

/// Idempotency: a second sync with no new activity must be a no-op.
/// This only passes if `sync_state.last_sync_timestamp` was persisted and
/// parsed back correctly across the two calls.
#[tokio::test]
async fn sync_is_idempotent_when_nothing_changed() {
    let (url, _h) = start_server().await;
    let local = device_db().await;
    let store = SurrealEventStore::new(local.clone());

    store
        .append(sample_event("device-a", "note-1"))
        .await
        .unwrap();

    let client = SyncClient::new(url, "device-a".into());
    let first = client.sync(&local).await.unwrap();
    assert_eq!(first.pushed, 1);
    assert_eq!(first.pulled, 0);

    let second = client.sync(&local).await.unwrap();
    assert_eq!(second.pulled, 0, "no remote events since last sync");
    assert_eq!(
        second.pushed, 0,
        "no new local events — sync_state must have persisted"
    );
}

/// Pull side: when the server holds events from another device, SyncClient
/// should fetch them and write them into the local store with preserved IDs.
#[tokio::test]
async fn sync_pulls_remote_events_into_local_store() {
    let (url, _h) = start_server().await;
    let http = reqwest::Client::new();

    http.post(format!("{url}/sync/push"))
        .json(&PushRequest {
            device_id: "device-b".into(),
            events: vec![sample_event("device-b", "note-remote")],
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let local = device_db().await;
    let client = SyncClient::new(url, "device-a".into());
    let result = client.sync(&local).await.unwrap();

    assert_eq!(result.pulled, 1, "should pull device-b's event");
    assert_eq!(result.pushed, 0, "device-a has nothing to push");

    let store = SurrealEventStore::new(local);
    let local_events = store.get_by_aggregate("note-remote").await.unwrap();
    assert_eq!(local_events.len(), 1);
    assert_eq!(local_events[0].device_id, "device-b");
    assert_eq!(local_events[0].event_type, "journal_entry_created");
}

/// Device filter on push: events pulled from other devices must NOT be
/// re-pushed back to the server on the next sync. Without this guarantee,
/// every sync would loop every event through every device.
#[tokio::test]
async fn sync_does_not_re_push_pulled_events() {
    let (url, _h) = start_server().await;
    let http = reqwest::Client::new();

    // Initial empty sync on device-a to establish its last_sync_timestamp.
    let local = device_db().await;
    let client = SyncClient::new(url.clone(), "device-a".into());
    let initial = client.sync(&local).await.unwrap();
    assert_eq!(initial.pushed, 0);
    assert_eq!(initial.pulled, 0);

    // Device B publishes an event via raw HTTP AFTER device-a's initial sync —
    // so this event will be pulled into device-a's local store on the next sync.
    http.post(format!("{url}/sync/push"))
        .json(&PushRequest {
            device_id: "device-b".into(),
            events: vec![sample_event("device-b", "note-from-b")],
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Device A creates one of its own events locally.
    let store = SurrealEventStore::new(local.clone());
    store
        .append(sample_event("device-a", "note-from-a"))
        .await
        .unwrap();

    // Second sync: pulls device-b's event, then pushes — but push must
    // ONLY contain device-a's own event, not the freshly pulled device-b one.
    let result = client.sync(&local).await.unwrap();
    assert_eq!(result.pulled, 1, "pulled device-b's event");
    assert_eq!(result.pushed, 1, "pushed device-a's event");

    let epoch = DateTime::parse_from_rfc3339("1970-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let pull_resp: PullResponse = http
        .post(format!("{url}/sync/pull"))
        .json(&PullRequest {
            device_id: "device-c".into(),
            since: epoch,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(
        pull_resp.events.len(),
        2,
        "Only 2 events should exist on server"
    );
    assert!(
        pull_resp
            .events
            .iter()
            .any(|event| event.device_id == "device-a")
    );
    assert!(
        pull_resp
            .events
            .iter()
            .any(|event| event.device_id == "device-b")
    );
}

/// A device that was offline for days must have its backlog delivered to a peer
/// whose cursor is already *ahead* of those events' author timestamps.
///
/// The server-issued cursor must never be compared with the author's clock, or a backlog
/// authored days ago sits below the cursor forever, silently. Device C is load-bearing: B's
/// cursor moves only when a pull returns something, so without C this passes on broken code.
#[tokio::test]
async fn offline_backlog_reaches_a_peer_whose_cursor_is_already_ahead() {
    let (url, _h) = start_server().await;

    // Device C publishes something current, so B's cursor advances to ~now.
    let db_c = device_db().await;
    let store_c = SurrealEventStore::new(db_c.clone());
    store_c
        .append(sample_event("device-c", "current"))
        .await
        .unwrap();
    SyncClient::new(url.clone(), "device-c".into())
        .sync(&db_c)
        .await
        .unwrap();

    let db_b = device_db().await;
    let client_b = SyncClient::new(url.clone(), "device-b".into());
    let warmup = client_b.sync(&db_b).await.unwrap();
    assert_eq!(
        warmup.pulled, 1,
        "B should pull C's event and move its cursor"
    );

    // Device A pushes work it authored days ago while offline — all of it
    // stamped *before* B's cursor.
    let db_a = device_db().await;
    let store_a = SurrealEventStore::new(db_a.clone());
    for (i, days_ago) in [4_i64, 3, 2, 1].iter().enumerate() {
        let mut ev = sample_event("device-a", &format!("backlog-{i}"));
        ev.timestamp = Utc::now() - chrono::Duration::days(*days_ago);
        store_a.append(ev).await.unwrap();
    }
    let pushed = SyncClient::new(url.clone(), "device-a".into())
        .sync(&db_a)
        .await
        .unwrap();
    assert_eq!(pushed.pushed, 4, "device A should push its whole backlog");

    // B pulls again. Every backlogged event must arrive despite its author
    // timestamp predating B's cursor.
    let result = client_b.sync(&db_b).await.unwrap();
    assert_eq!(
        result.pulled, 4,
        "backlog authored before the peer's cursor was dropped — the mixed-clock bug"
    );

    let store_b = SurrealEventStore::new(db_b.clone());
    for i in 0..4 {
        let got = store_b
            .get_by_aggregate(&format!("backlog-{i}"))
            .await
            .unwrap();
        assert_eq!(got.len(), 1, "backlog-{i} missing on the peer");
    }

    // And a further sync with nothing new stays a no-op.
    let quiet = client_b.sync(&db_b).await.unwrap();
    assert_eq!(quiet.pulled, 0, "cursor failed to advance past the backlog");
}

/// One event the server refuses must not wedge every other event behind it.
///
/// The server 400s a whole chunk for one bad event, so without an escape the client resends
/// it forever and every outbound event stops. The push-side twin of `apply_events_resilient`.
#[tokio::test]
async fn one_rejected_event_does_not_wedge_the_rest_of_the_push() {
    let (url, _h) = start_server().await;
    let local = device_db().await;
    let store = SurrealEventStore::new(local.clone());

    store
        .append(sample_event("device-a", "good-1"))
        .await
        .unwrap();

    // An event type the server's `EventType::from_str` will not accept.
    let mut poison = sample_event("device-a", "poison");
    poison.event_type = "definitely_not_a_real_event_type".into();
    store.append(poison).await.unwrap();

    store
        .append(sample_event("device-a", "good-2"))
        .await
        .unwrap();

    let client = SyncClient::new(url.clone(), "device-a".into());
    let result = client.sync(&local).await.expect("push must not error out");

    assert_eq!(result.pushed, 2, "both good events should have landed");

    // The queue drained: a second sync has nothing left to send, i.e. the
    // watermark advanced instead of sticking behind the poison event.
    let again = client
        .sync(&local)
        .await
        .expect("second sync must not error");
    assert_eq!(
        again.pushed, 0,
        "push watermark stuck behind the rejected event"
    );
}

/// A reconcile recovers what the cursors stepped over, both ways: events the server holds that
/// the device lacks are fetched, and events the device authored that the server lacks are
/// pushed. Nothing already on both sides moves.
#[tokio::test]
async fn reconcile_moves_only_what_each_side_lacks() {
    let (url, _h) = start_server().await;
    let http = reqwest::Client::new();
    let with_id = |device: &str, id: &str| NewEvent {
        id: Some(id.into()),
        ..sample_event(device, id)
    };

    // The server holds three of device-b's events and one of device-a's.
    http.post(format!("{url}/sync/push"))
        .json(&PushRequest {
            device_id: "device-b".into(),
            events: vec![
                with_id("device-b", "b-1"),
                with_id("device-b", "b-2"),
                with_id("device-b", "b-3"),
            ],
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    http.post(format!("{url}/sync/push"))
        .json(&PushRequest {
            device_id: "device-a".into(),
            events: vec![with_id("device-a", "a-1")],
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Device-a holds b-1, and both of its own events.
    let local = device_db().await;
    let store = SurrealEventStore::new(local.clone());
    for (device, id) in [
        ("device-b", "b-1"),
        ("device-a", "a-1"),
        ("device-a", "a-2"),
    ] {
        store.append(with_id(device, id)).await.unwrap();
    }

    let client = SyncClient::new(url.clone(), "device-a".into());
    assert_eq!(client.reconciled_pass(&local).await.unwrap(), 0);
    let outcome = client.reconcile(&local).await.unwrap();
    assert_eq!((outcome.fetched, outcome.pushed), (2, 1));
    assert!(outcome.needs_rebuild());

    for id in ["b-2", "b-3"] {
        assert_eq!(
            store.get_by_aggregate(id).await.unwrap().len(),
            1,
            "{id} not fetched"
        );
    }
    let server: PullResponse = http
        .post(format!("{url}/sync/pull"))
        .json(&PullRequest {
            device_id: "verifier".into(),
            since: DateTime::<Utc>::UNIX_EPOCH,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        server.events.iter().any(|e| e.id == "a-2"),
        "a-2 not pushed"
    );

    // Nothing is left to move, and the pass is recorded.
    let again = client.reconcile(&local).await.unwrap();
    assert_eq!((again.fetched, again.pushed), (0, 0));
    client.mark_reconciled(&local, 1).await.unwrap();
    assert_eq!(client.reconciled_pass(&local).await.unwrap(), 1);
}

/// A reconcile moves events older than ones each side already folded, and neither side's
/// journal goes back to the older body: the device folds what it fetched in the order it
/// stored them, and the server folds what was pushed on arrival (ruling 140, review L-C1).
#[tokio::test]
async fn a_reconciled_older_autosave_never_replaces_a_newer_body() {
    use omni_me_core::events::{NotesProjection, ProjectionRunner};

    let (url, server_db, _h) = common::start_server_with_db().await;
    let http = reqwest::Client::new();
    let at = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
    let autosave = |device: &str, id: &str, date: &str, body: &str, when: &str| NewEvent {
        id: Some(id.into()),
        event_type: "journal_entry_updated".into(),
        aggregate_id: date.into(),
        timestamp: at(when),
        device_id: device.into(),
        payload: serde_json::json!({ "journal_id": date, "raw_text": body }),
    };
    let journal = |db: omni_me_core::db::Database, date: &'static str| async move {
        let mut resp = db
            .query("SELECT VALUE raw_text FROM type::record('journal_entries', $d)")
            .bind(("d", date))
            .await
            .unwrap();
        let rows: Vec<String> = resp.take(0).unwrap();
        rows.into_iter().next()
    };

    // Fetch leg: the server holds device-b's 10:02 save of the 12th, which device-a stepped
    // over; device-a has folded its own 10:05 save of that day.
    // Push leg: the server has folded device-b's 10:05 save of the 13th; device-a's 10:02 save
    // of that day never reached it.
    http.post(format!("{url}/sync/push"))
        .json(&PushRequest {
            device_id: "device-b".into(),
            events: vec![
                autosave(
                    "device-b",
                    "b-old",
                    "2026-12-12",
                    "10:02 from b",
                    "2026-12-12T10:02:00Z",
                ),
                autosave(
                    "device-b",
                    "b-new",
                    "2026-12-13",
                    "10:05 from b",
                    "2026-12-13T10:05:00Z",
                ),
            ],
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let local = device_db().await;
    let runner = ProjectionRunner::new(local.clone(), vec![Box::new(NotesProjection)]);
    runner.init_all().await.unwrap();
    let store = SurrealEventStore::new(local.clone());
    let mut held = Vec::new();
    for e in [
        autosave(
            "device-a",
            "a-new",
            "2026-12-12",
            "10:05 from a",
            "2026-12-12T10:05:00Z",
        ),
        autosave(
            "device-a",
            "a-old",
            "2026-12-13",
            "10:02 from a",
            "2026-12-13T10:02:00Z",
        ),
    ] {
        held.push(store.append(e).await.unwrap());
    }
    runner.apply_events(&held).await.unwrap();

    let client = SyncClient::new(url.clone(), "device-a".into());
    let outcome = client.reconcile(&local).await.unwrap();
    assert_eq!((outcome.fetched, outcome.pushed), (2, 2));

    // The owed rebuild replays in the order this device stored its events, so the fetched
    // older save folds last, the order that used to win.
    runner.init_all().await.unwrap();
    assert_eq!(
        journal(local.clone(), "2026-12-12").await.as_deref(),
        Some("10:05 from a"),
        "the fetched 10:02 save replaced the device's newer body"
    );
    assert_eq!(
        journal(server_db.clone(), "2026-12-13").await.as_deref(),
        Some("10:05 from b"),
        "the pushed 10:02 save replaced the server's newer body"
    );
    for date in ["2026-12-12", "2026-12-13"] {
        assert_eq!(
            journal(local.clone(), date).await,
            journal(server_db.clone(), date).await,
            "device and server disagree on {date}"
        );
    }
}

/// More ids than one `/sync/ids` page (5,000): reconcile follows `next` past the boundary
/// (review T9), against the real page size rather than one shrunk for the test.
#[tokio::test]
async fn reconcile_reads_past_the_first_id_page() {
    const HELD: usize = 5_002;
    let (url, server_db, _h) = common::start_server_with_db().await;
    let server = SurrealEventStore::new(server_db);
    let events: Vec<NewEvent> = (0..HELD)
        .map(|i| {
            let id = format!("b-{i:05}");
            NewEvent {
                id: Some(id.clone()),
                ..sample_event("device-b", &id)
            }
        })
        .collect();
    for chunk in events.chunks(500) {
        server.append_batch(chunk.to_vec()).await.unwrap();
    }

    let local = device_db().await;
    let client = SyncClient::new(url, "device-a".into());
    assert_eq!(client.reconcile(&local).await.unwrap().fetched, HELD);
    assert_eq!(client.reconcile(&local).await.unwrap().fetched, 0);
}
