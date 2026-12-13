//! Every fold that writes a value settles by edit time, whatever order its events arrive in:
//! `docs/src/sync.md` § "Edit-time order". Each test folds the same events in authoring order
//! and in another order, and the two must agree.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::{
    AssistantProjection, BudgetProjection, EventStore, NewEvent, NotesProjection, PeopleProjection,
    Projection, ProjectionRunner, RoutinesProjection, SurrealEventStore, TasksProjection,
};
use crate::db::Database;

fn ev(kind: &str, aggregate: &str, at: &str, id: &str, payload: Value) -> NewEvent {
    NewEvent {
        id: Some(id.into()),
        event_type: kind.into(),
        aggregate_id: aggregate.into(),
        timestamp: DateTime::parse_from_rfc3339(at)
            .unwrap()
            .with_timezone(&Utc),
        device_id: "d".into(),
        payload,
    }
}

/// Store and fold `events` one at a time, in the order given.
async fn fold(projections: Vec<Box<dyn Projection>>, events: &[NewEvent]) -> Database {
    let db = crate::db::test_db().await;
    let runner = ProjectionRunner::new(db.clone(), projections);
    runner.init_all().await.unwrap();
    let store = SurrealEventStore::new(db.clone());
    for e in events {
        let stored = store.append(e.clone()).await.unwrap();
        runner.apply_events(&[stored]).await.unwrap();
    }
    db
}

async fn one(db: &Database, sql: &str) -> Value {
    let mut resp = db.query(sql).await.unwrap();
    let rows: Vec<surrealdb::types::Value> = resp.take(0).unwrap();
    rows.into_iter()
        .next()
        .map(|v| v.into_json_value())
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn an_older_autosave_arriving_last_leaves_the_newer_body() {
    let day = "2026-12-12";
    let created = ev(
        "journal_entry_created",
        day,
        "2026-12-12T09:00:00Z",
        "e1",
        json!({"journal_id": day, "date": day, "raw_text": "first"}),
    );
    let older = ev(
        "journal_entry_updated",
        day,
        "2026-12-12T10:02:00Z",
        "e2",
        json!({"raw_text": "10:02"}),
    );
    let newer = ev(
        "journal_entry_updated",
        day,
        "2026-12-12T10:05:00Z",
        "e3",
        json!({"raw_text": "10:05"}),
    );
    let sql = "SELECT VALUE raw_text FROM journal_entries";
    for order in [
        vec![created.clone(), older.clone(), newer.clone()],
        vec![created.clone(), newer.clone(), older.clone()],
        vec![newer.clone(), older.clone(), created.clone()],
    ] {
        let db = fold(vec![Box::new(NotesProjection)], &order).await;
        assert_eq!(one(&db, sql).await, json!("10:05"));
    }
}

#[tokio::test]
async fn a_rename_before_its_create_keeps_the_new_title_and_the_body() {
    let created = ev(
        "generic_note_created",
        "N1",
        "2026-12-12T09:00:00Z",
        "e1",
        json!({"title": "old", "raw_text": "body"}),
    );
    let renamed = ev(
        "generic_note_renamed",
        "N1",
        "2026-12-12T09:30:00Z",
        "e2",
        json!({"title": "new"}),
    );
    let db = fold(vec![Box::new(NotesProjection)], &[renamed, created]).await;
    assert_eq!(
        one(&db, "SELECT title, raw_text FROM generic_notes").await,
        json!({"title": "new", "raw_text": "body"})
    );
}

#[tokio::test]
async fn a_transaction_deleted_before_its_create_arrives_stays_deleted() {
    let recorded = ev(
        "transaction_recorded",
        "T1",
        "2026-12-12T09:00:00Z",
        "e1",
        json!({"txn_id": "T1", "date": "2026-12-12", "description": "Coffee",
               "postings": [
                   {"account": "Assets:Cash", "commodity": "CAD", "amount": "-5"},
                   {"account": "Expenses:Coffee", "commodity": "CAD", "amount": "5"}]}),
    );
    let deleted = ev(
        "transaction_deleted",
        "T1",
        "2026-12-12T09:10:00Z",
        "e2",
        json!({"txn_id": "T1"}),
    );
    let db = fold(vec![Box::new(BudgetProjection)], &[deleted, recorded]).await;
    assert_eq!(
        one(&db, "SELECT VALUE removed FROM transactions").await,
        json!(true),
        "a late create brought a deleted transaction back (ruling 142)"
    );
}

#[tokio::test]
async fn a_tick_and_its_undo_settle_by_edit_time() {
    let tick = ev(
        "routine_item_completed",
        "I1",
        "2026-12-12T08:00:00Z",
        "e1",
        json!({"item_id": "I1", "group_id": "G1", "date": "2026-12-12",
               "completed_at": "2026-12-12T08:00:00Z"}),
    );
    let undo = ev(
        "routine_item_completion_undone",
        "I1",
        "2026-12-12T08:01:00Z",
        "e2",
        json!({"item_id": "I1", "date": "2026-12-12"}),
    );
    let count = "SELECT VALUE count() FROM routine_completions GROUP ALL";
    for order in [
        vec![tick.clone(), undo.clone()],
        vec![undo.clone(), tick.clone()],
    ] {
        let db = fold(vec![Box::new(RoutinesProjection)], &order).await;
        assert_eq!(
            one(&db, count).await,
            Value::Null,
            "the undo is the later act"
        );
    }
}

#[tokio::test]
async fn his_approval_beats_a_server_lapse_in_either_order() {
    let made = ev(
        "assistant_proposal_made",
        "P1",
        "2026-12-12T07:00:00Z",
        "e1",
        json!({"proposal_id": "P1", "thread_id": "T", "message_id": "M",
               "action": "plan.set", "args": {}, "rationale": "", "reversible": true}),
    );
    let approved = ev(
        "assistant_proposal_decided",
        "P1",
        "2026-12-12T09:40:00Z",
        "e2",
        json!({"proposal_id": "P1", "decision": "accepted"}),
    );
    let lapsed = ev(
        "assistant_proposal_decided",
        "P1",
        "2026-12-12T10:00:00Z",
        "e3",
        json!({"proposal_id": "P1", "decision": "rejected", "reason": "lapsed"}),
    );
    let sql = "SELECT VALUE decision FROM assistant_proposals";
    for order in [
        vec![made.clone(), approved.clone(), lapsed.clone()],
        vec![made.clone(), lapsed.clone(), approved.clone()],
    ] {
        let db = fold(vec![Box::new(AssistantProjection)], &order).await;
        assert_eq!(one(&db, sql).await, json!("accepted"), "ruling 141");
    }
}

#[tokio::test]
async fn his_later_decision_still_replaces_his_earlier_one() {
    let first = ev(
        "assistant_proposal_decided",
        "P1",
        "2026-12-12T09:00:00Z",
        "e1",
        json!({"proposal_id": "P1", "decision": "accepted"}),
    );
    let second = ev(
        "assistant_proposal_decided",
        "P1",
        "2026-12-12T09:05:00Z",
        "e2",
        json!({"proposal_id": "P1", "decision": "rejected", "reason": "skip today"}),
    );
    let db = fold(vec![Box::new(AssistantProjection)], &[second, first]).await;
    assert_eq!(
        one(&db, "SELECT VALUE decision FROM assistant_proposals").await,
        json!("rejected")
    );
}

#[tokio::test]
async fn a_rename_folding_before_the_person_exists_is_kept() {
    let added = ev(
        "person_added",
        "PE1",
        "2026-12-12T09:00:00Z",
        "e1",
        json!({"person_id": "PE1", "name": "first name", "provisional": true}),
    );
    let renamed = ev(
        "person_updated",
        "PE1",
        "2026-12-12T09:30:00Z",
        "e2",
        json!({"person_id": "PE1", "name": "corrected name", "confirmed": true}),
    );
    let db = fold(vec![Box::new(PeopleProjection)], &[renamed, added]).await;
    assert_eq!(
        one(&db, "SELECT name, provisional FROM people").await,
        json!({"name": "corrected name", "provisional": false})
    );
}

#[tokio::test]
async fn a_late_timer_step_replays_the_timer_in_edit_time_order() {
    let created = ev(
        "task_created",
        "TK",
        "2026-12-03T09:00:00Z",
        "e0",
        json!({"task_id": "TK", "title": "take-home"}),
    );
    let step = |kind: &str, at: &str, id: &str| ev(kind, "TK", at, id, json!({"task_id": "TK"}));
    let start = step("task_timer_started", "2026-12-03T14:00:00Z", "e1");
    let pause = step("task_timer_paused", "2026-12-03T15:00:00Z", "e2");
    let resume = step("task_timer_started", "2026-12-03T15:30:00Z", "e3");
    let stop = step("task_timer_stopped", "2026-12-03T16:30:00Z", "e4");
    let sql = "SELECT active_secs_total, elapsed_secs_total FROM tasks";
    let expected = json!({"active_secs_total": 2 * 3600, "elapsed_secs_total": 150 * 60});
    for order in [
        vec![
            created.clone(),
            start.clone(),
            pause.clone(),
            resume.clone(),
            stop.clone(),
        ],
        vec![
            created.clone(),
            start.clone(),
            resume.clone(),
            stop.clone(),
            pause.clone(),
        ],
        vec![
            stop.clone(),
            pause.clone(),
            created.clone(),
            resume.clone(),
            start.clone(),
        ],
    ] {
        let db = fold(vec![Box::new(TasksProjection)], &order).await;
        assert_eq!(one(&db, sql).await, expected);
    }
}
