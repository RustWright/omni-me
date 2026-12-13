//! Review T6: what today's build writes must keep decoding after a type changes. Folds
//! `fixtures/event_corpus.json` through the projections that own its events. A projection skips
//! a payload it cannot read with one warning, which here leaves a table empty and fails; a
//! reader drops a body it cannot read the same way.

use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{
    CalendarAnswer, EventStore, EventType, NewEvent, PeopleProjection, PlanningProjection,
    ProjectionRunner, SurrealEventStore, TasksProjection, validate_payload,
};
use crate::calendar::CalendarEvent;
use crate::people::{FactRecordedPayload, MentionAnswer};
use crate::planning::goals::MonthGoals;
use crate::planning::places::Place;
use crate::planning::plan::AcceptedPlan;

/// Every table the three projections write, each of which the corpus fills.
const TABLES: &[&str] = &[
    "calendar_events",
    "calendar_answers",
    "planning_places",
    "planning_travel",
    "day_plans",
    "block_timers",
    "month_goals",
    "calendar_reads",
    "hub_trial_weeks",
    "block_reasons",
    "people",
    "people_mentions",
    "people_answers",
    "people_exclusions",
    "people_addresses",
    "people_facts",
    "tasks",
    "task_projects",
    "hub_indexes",
    "hub_tasks",
    "feed_deadlines",
    "deadline_feeds",
];

fn corpus() -> Value {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/event_corpus.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("cannot parse {}: {e}", path.display()))
}

#[tokio::test]
async fn every_corpus_event_decodes_and_fills_its_tables() {
    let corpus = corpus();
    let events = corpus["events"].as_array().expect("events");
    assert!(
        !events.is_empty(),
        "an empty corpus would pass having checked nothing"
    );

    let db = crate::db::test_db().await;
    let runner = ProjectionRunner::new(
        db.clone(),
        vec![
            Box::new(PlanningProjection),
            Box::new(PeopleProjection),
            Box::new(TasksProjection),
        ],
    );
    runner.init_all().await.unwrap();
    let store = SurrealEventStore::new(db.clone());
    for (i, e) in events.iter().enumerate() {
        let kind = e["type"].as_str().expect("type");
        let event_type =
            EventType::from_str(kind).unwrap_or_else(|_| panic!("`{kind}` is not an event type"));
        validate_payload(&event_type, &e["payload"])
            .unwrap_or_else(|err| panic!("entry {i}, {kind}: {err}"));
        let stored = store
            .append(NewEvent {
                id: Some(format!("corpus-{i:02}")),
                event_type: kind.into(),
                aggregate_id: e["aggregate"].as_str().expect("aggregate").into(),
                timestamp: e["at"].as_str().expect("at").parse().unwrap(),
                device_id: "corpus".into(),
                payload: e["payload"].clone(),
            })
            .await
            .unwrap();
        runner.apply_events(&[stored]).await.unwrap();
    }

    for table in TABLES {
        let mut resp = db
            .query(format!("SELECT count() AS n FROM {table} GROUP ALL"))
            .await
            .unwrap();
        let rows: Vec<Value> = resp.take(0).unwrap();
        let n = rows.first().and_then(|r| r["n"].as_u64()).unwrap_or(0);
        assert!(n > 0, "{table} is empty: an event for it no longer decodes");
    }

    // The readers decode what the folds stored.
    assert!(
        !crate::calendar::sync::recorded(&db, None)
            .await
            .unwrap()
            .is_empty()
    );
    let day = "2026-12-07".parse().unwrap();
    assert!(
        crate::planning::plan::accepted(&db, day)
            .await
            .unwrap()
            .is_some()
    );
    let everyone = crate::people::records::everyone(&db).await.unwrap();
    let ada = everyone
        .iter()
        .find(|p| p.id == "p1")
        .expect("p1 is read back");
    assert_eq!(ada.facts.len(), 1, "f1 kept, f2 retracted");
}

fn decodes<T: DeserializeOwned>(bodies: &Value, table: &str) {
    serde_json::from_value::<T>(bodies[table].clone())
        .unwrap_or_else(|e| panic!("a stored {table} body no longer decodes: {e}"));
}

/// Bodies already stored on devices, decoded by the types their readers use.
#[test]
fn every_stored_body_in_the_corpus_decodes() {
    let corpus = corpus();
    let bodies = &corpus["bodies"];
    decodes::<CalendarEvent>(bodies, "calendar_events");
    decodes::<AcceptedPlan>(bodies, "day_plans");
    decodes::<CalendarAnswer>(bodies, "calendar_answers");
    decodes::<MentionAnswer>(bodies, "people_answers");
    decodes::<MonthGoals>(bodies, "month_goals");
    decodes::<Place>(bodies, "planning_places");
    decodes::<FactRecordedPayload>(bodies, "people_facts");
}
