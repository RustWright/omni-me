//! Why a planned block ran long or short: asked in the evening shutdown, tallied for the weekly
//! plan and the monthly review. Rationale: `docs/src/planning.md` § Why a block missed its time.

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use surrealdb::types::SurrealValue;

use super::plan;
use crate::db::Database;

/// The action's name, matched where the brief names it.
pub const BLOCK_WHY: &str = "block.why";
/// The reasons an answer may give, as the brief lists them.
pub const REASONS: &[&str] = &[
    "energy",
    "distraction",
    "interruptions",
    "method",
    "estimate",
    "other",
];
/// Most blocks one evening asks about: the largest misses first.
pub const MAX_ASKED: usize = 3;
/// Longest note an answer may carry.
pub const MAX_ANSWER_CHARS: usize = 200;

/// A block whose time ran over or under its plan by enough to ask about.
#[derive(Debug, Clone, PartialEq)]
pub struct Miss {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub title: String,
    pub planned_min: i64,
    /// Elapsed, not active: scheduling calibrates on day time spent (ruling 93).
    pub took_min: i64,
}

/// Off by more than 15 minutes and by more than a quarter of the plan.
pub fn is_miss(planned_min: i64, took_min: i64) -> bool {
    let off = (took_min - planned_min).abs();
    off > 15 && off * 4 > planned_min
}

/// One reason, as `block_reasons_given` carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockReason {
    /// The block's start in his time, `HH:MM`, as the brief lists it.
    pub start: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One evening's answers. `aggregate_id` is the date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockReasons {
    pub date: NaiveDate,
    pub answers: Vec<BlockReason>,
}

/// An answer written `HH:MM reason` or `HH:MM reason: note`.
pub fn parse_answer(text: &str) -> Result<BlockReason, String> {
    let shape = || "is not written \"HH:MM reason\" or \"HH:MM reason: note\"".to_string();
    let (time, rest) = text.trim().split_once(' ').ok_or_else(shape)?;
    let start = NaiveTime::parse_from_str(time, "%H:%M").map_err(|_| shape())?;
    let (reason, note) = match rest.split_once(':') {
        Some((r, n)) => (
            r.trim(),
            Some(n.trim().to_string()).filter(|n| !n.is_empty()),
        ),
        None => (rest.trim(), None),
    };
    let reason = reason.to_lowercase();
    if !REASONS.contains(&reason.as_str()) {
        return Err(format!("gives a reason not one of {}", REASONS.join(", ")));
    }
    Ok(BlockReason {
        start: start.format("%H:%M").to_string(),
        reason,
        note,
    })
}

pub fn valid_answer(text: &str) -> Result<(), String> {
    parse_answer(text).map(|_| ())
}

#[derive(SurrealValue)]
struct ReasonRow {
    start: String,
    reason: String,
}

/// The day's blocks that missed their time and have no reason yet, largest miss first, at most
/// [`MAX_ASKED`]. A block whose timer still runs, or never ran, is not a miss.
pub async fn misses(
    db: &Database,
    date: NaiveDate,
    tz: chrono_tz::Tz,
) -> Result<Vec<Miss>, String> {
    let Some(p) = plan::accepted(db, date).await? else {
        return Ok(Vec::new());
    };
    let answered: Vec<String> = reasons_between(db, date, date)
        .await?
        .into_iter()
        .map(|r| r.start)
        .collect();
    let mut out = Vec::new();
    for b in &p.blocks {
        if answered.contains(&b.start.with_timezone(&tz).format("%H:%M").to_string()) {
            continue;
        }
        let Some((_, t)) = super::reminders::timer(db, date, b.start).await? else {
            continue;
        };
        if t.running {
            continue;
        }
        let planned_min = (b.end - b.start).num_minutes();
        let took_min = t.elapsed_total / 60;
        if is_miss(planned_min, took_min) {
            out.push(Miss {
                start: b.start,
                end: b.end,
                title: b.title.clone(),
                planned_min,
                took_min,
            });
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse((m.took_min - m.planned_min).abs()));
    out.truncate(MAX_ASKED);
    Ok(out)
}

async fn reasons_between(
    db: &Database,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<ReasonRow>, String> {
    db.query(
        "SELECT start, reason FROM block_reasons WHERE date >= $from AND date <= $to
         ORDER BY date, start",
    )
    .bind(("from", from.to_string()))
    .bind(("to", to.to_string()))
    .await
    .map_err(|e| e.to_string())?
    .take(0)
    .map_err(|e| e.to_string())
}

/// Each reason's count over `from..=to`, most common first.
pub async fn tally(
    db: &Database,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<(String, usize)>, String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for r in reasons_between(db, from, to).await? {
        match counts.iter_mut().find(|(k, _)| *k == r.reason) {
            Some((_, n)) => *n += 1,
            None => counts.push((r.reason, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(counts)
}

/// `3 estimate, 1 interruptions`, or `None` with nothing given.
pub fn tally_line(counts: &[(String, usize)]) -> Option<String> {
    (!counts.is_empty()).then(|| {
        counts
            .iter()
            .map(|(r, n)| format!("{n} {r}"))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::ALL_FEATURES;
    use crate::events::{
        EventType, EventWriter, NewEvent, PlanningProjection, ProjectionRunner, SurrealEventStore,
    };

    #[test]
    fn a_miss_is_off_by_15_minutes_and_a_quarter() {
        assert!(is_miss(60, 105));
        assert!(is_miss(60, 40), "short counts too");
        assert!(!is_miss(60, 75), "15 is not more than 15");
        assert!(!is_miss(120, 145), "25 is less than a quarter of 120");
        assert!(is_miss(120, 151));
    }

    #[test]
    fn answers_parse_with_and_without_a_note() {
        assert_eq!(
            parse_answer("9:30 Estimate").unwrap(),
            BlockReason {
                start: "09:30".into(),
                reason: "estimate".into(),
                note: None
            }
        );
        assert_eq!(
            parse_answer("14:00 interruptions: two calls").unwrap().note,
            Some("two calls".into())
        );
        assert!(parse_answer("14:00 tired").is_err(), "not a listed reason");
        assert!(parse_answer("estimate").is_err(), "no time");
    }

    #[tokio::test]
    async fn the_tally_counts_each_reason_in_the_range() {
        let db = crate::db::test_db().await;
        let store = Arc::new(SurrealEventStore::new(db.clone()));
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(PlanningProjection)]);
        runner.init_all().await.unwrap();
        let writer = EventWriter::new(store, runner, ALL_FEATURES.iter().copied().collect(), "d");
        for (date, answers) in [
            (
                "2027-01-04",
                vec!["09:00 estimate", "14:00 interruptions: calls"],
            ),
            ("2027-01-05", vec!["09:00 estimate"]),
            ("2027-01-20", vec!["09:00 energy"]),
        ] {
            let payload = BlockReasons {
                date: date.parse().unwrap(),
                answers: answers.iter().map(|a| parse_answer(a).unwrap()).collect(),
            };
            writer
                .append_new(NewEvent {
                    id: None,
                    event_type: EventType::BlockReasonsGiven.to_string(),
                    aggregate_id: date.into(),
                    timestamp: Utc::now(),
                    device_id: "d".into(),
                    payload: serde_json::to_value(&payload).unwrap(),
                })
                .await
                .unwrap();
        }
        let day = |s: &str| s.parse::<NaiveDate>().unwrap();
        let week = tally(&db, day("2027-01-01"), day("2027-01-07"))
            .await
            .unwrap();
        assert_eq!(
            tally_line(&week).as_deref(),
            Some("2 estimate, 1 interruptions")
        );
        assert_eq!(tally_line(&[]), None);
    }
}
