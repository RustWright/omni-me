//! The hub surfacing trial (ruling 92): which hub items each weekly plan listed, and which he
//! acted on within the week. Rationale: `docs/src/planning.md` § The hub trial.
//!
//! The record is a query over one event per weekly plan, never a counter: each carries the items
//! listed now and those of last week's since taken over or closed in their index.

use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use surrealdb::types::SurrealValue;

use crate::config::{ConfigKey, Layer, ResolvedConfig};
use crate::db::Database;
use crate::events::{EventType, NewEvent};

/// Weekly plans the trial runs for; one more scores the last of them.
pub const TRIAL_WEEKS: usize = 4;

/// One weekly plan's hub listing. `aggregate_id` is `week`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubTrialWeek {
    /// The date the weekly plan was raised, in his zone.
    pub week: NaiveDate,
    /// Hub ids listed under "Waiting on the user".
    pub listed: Vec<String>,
    /// Of the previous week's `listed`, those since taken over or no longer open in their index.
    pub acted: Vec<String>,
}

/// The trial's result, once a weekly plan has scored the last trial week.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// Listings over the trial weeks: an item listed three weeks running counts three times.
    pub listed: usize,
    pub acted: usize,
}

/// Of `previous`, the items taken over as native tasks or gone from the open hub items: closed,
/// cut, or removed from their index.
pub fn acted_of(previous: &[String], taken: &[String], open: &[String]) -> Vec<String> {
    previous
        .iter()
        .filter(|id| taken.contains(id) || !open.contains(id))
        .cloned()
        .collect()
}

/// The result over weeks in date order, or `None` until the week after the trial's last.
pub fn outcome_of(weeks: &[HubTrialWeek]) -> Option<Outcome> {
    if weeks.len() <= TRIAL_WEEKS {
        return None;
    }
    Some(Outcome {
        listed: weeks[..TRIAL_WEEKS].iter().map(|w| w.listed.len()).sum(),
        acted: weeks[1..=TRIAL_WEEKS].iter().map(|w| w.acted.len()).sum(),
    })
}

#[derive(SurrealValue)]
struct WeekRow {
    week: String,
    listed: Vec<String>,
    acted: Vec<String>,
}

async fn weeks(db: &Database) -> Result<Vec<HubTrialWeek>, String> {
    let rows: Vec<WeekRow> = db
        .query("SELECT week, listed, acted FROM hub_trial_weeks ORDER BY week ASC")
        .await
        .map_err(|e| e.to_string())?
        .take(0)
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(HubTrialWeek {
                week: r.week.parse().ok()?,
                listed: r.listed,
                acted: r.acted,
            })
        })
        .collect())
}

/// The trial's result while he has not set the switch himself; `None` once he has, or before
/// the trial is over.
pub async fn pending_outcome(
    db: &Database,
    config: &ResolvedConfig,
) -> Result<Option<Outcome>, String> {
    if config.get(ConfigKey::PlanningHubSurfacing).1 != Layer::Default {
        return Ok(None);
    }
    Ok(outcome_of(&weeks(db).await?))
}

/// The event recording this weekly plan's listing, or `None` when surfacing is off, the trial
/// is decided, or this week is already recorded.
pub async fn week_event(
    db: &Database,
    config: &ResolvedConfig,
    device_id: &str,
) -> Result<Option<NewEvent>, String> {
    let decided = config.get(ConfigKey::PlanningHubSurfacing).1 != Layer::Default;
    if decided || !config.bool_of(ConfigKey::PlanningHubSurfacing) {
        return Ok(None);
    }
    let today = Utc::now().with_timezone(&config.user_zone()).date_naive();
    let recorded = weeks(db).await?;
    if recorded.iter().any(|w| w.week == today) {
        return Ok(None);
    }
    let waiting = crate::tasks::queries::waiting(
        db,
        today,
        config.int_of(ConfigKey::PlanningIndexStaleDays),
        config.int_of(ConfigKey::PlanningTaskStaleDays),
    )
    .await
    .map_err(|e| e.to_string())?;
    let listed: Vec<String> = waiting.hub.into_iter().map(|h| h.hub_id).collect();
    let acted = match recorded.iter().rev().find(|w| w.week < today) {
        Some(last) => {
            let mut resp = db
                .query(
                    "SELECT VALUE hub_id FROM tasks WHERE hub_id != NONE;
                     SELECT VALUE hub_id FROM hub_tasks WHERE is_open = true;",
                )
                .await
                .map_err(|e| e.to_string())?;
            let taken: Vec<String> = resp.take(0).map_err(|e| e.to_string())?;
            let open: Vec<String> = resp.take(1).map_err(|e| e.to_string())?;
            acted_of(&last.listed, &taken, &open)
        }
        None => Vec::new(),
    };
    week_record(today, listed, acted, device_id).map(Some)
}

fn week_record(
    week: NaiveDate,
    listed: Vec<String>,
    acted: Vec<String>,
    device_id: &str,
) -> Result<NewEvent, String> {
    let payload = HubTrialWeek {
        week,
        listed,
        acted,
    };
    Ok(NewEvent {
        id: None,
        event_type: EventType::HubTrialWeek.to_string(),
        aggregate_id: week.to_string(),
        timestamp: Utc::now(),
        device_id: device_id.to_string(),
        payload: serde_json::to_value(&payload).map_err(|e| e.to_string())?,
    })
}

/// The brief's line once the trial is over and undecided.
pub fn line(o: &Outcome) -> String {
    format!(
        "Hub trial over: across the last {TRIAL_WEEKS} weekly plans, hub items were listed {} \
         times and acted on within the week {} times. These are past counts, not items waiting \
         now; only the items listed above are waiting. In the weekly plan only, ask once whether \
         hub items should keep surfacing; the user decides it with \"Show waiting items from \
         project task lists\" in Settings, Planning.",
        o.listed, o.acted
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::ALL_FEATURES;
    use crate::events::{EventWriter, PlanningProjection, ProjectionRunner, SurrealEventStore};

    fn ids(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    fn week(date: &str, listed: &[&str], acted: &[&str]) -> HubTrialWeek {
        HubTrialWeek {
            week: date.parse().unwrap(),
            listed: ids(listed),
            acted: ids(acted),
        }
    }

    #[test]
    fn taken_over_or_no_longer_open_is_acted() {
        let previous = ids(&["a-1", "a-2", "a-3"]);
        let taken = ids(&["a-1"]);
        let open = ids(&["a-1", "a-3"]);
        assert_eq!(acted_of(&previous, &taken, &open), ["a-1", "a-2"]);
    }

    #[test]
    fn the_week_after_the_last_scores_it() {
        let mut weeks = vec![
            week("2027-01-03", &["a", "b"], &[]),
            week("2027-01-10", &["b", "c"], &["a"]),
            week("2027-01-17", &["c"], &[]),
            week("2027-01-24", &["c", "d"], &["c"]),
        ];
        assert_eq!(outcome_of(&weeks), None, "week 4 not yet scored");
        weeks.push(week("2027-01-31", &["d"], &["d"]));
        assert_eq!(
            outcome_of(&weeks),
            Some(Outcome {
                listed: 7,
                acted: 3
            })
        );
    }

    #[tokio::test]
    async fn the_projection_keeps_one_row_per_week() {
        let db = crate::db::test_db().await;
        let store = Arc::new(SurrealEventStore::new(db.clone()));
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(PlanningProjection)]);
        runner.init_all().await.unwrap();
        let writer = EventWriter::new(store, runner, ALL_FEATURES.iter().copied().collect(), "d");
        let day = |s: &str| s.parse::<NaiveDate>().unwrap();
        for (date, listed, acted) in [
            ("2027-01-10", ids(&["b"]), ids(&["a"])),
            ("2027-01-03", ids(&["a", "b"]), vec![]),
        ] {
            let e = week_record(day(date), listed, acted, "d").unwrap();
            writer.append_new(e).await.unwrap();
        }
        let got = weeks(&db).await.unwrap();
        assert_eq!(
            got,
            [
                week("2027-01-03", &["a", "b"], &[]),
                week("2027-01-10", &["b"], &["a"])
            ]
        );
    }
}
