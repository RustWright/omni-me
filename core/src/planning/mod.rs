//! Planning: free time, fit and places, computed in code for the planning model (ruling 112).
//! Rationale: `docs/src/planning.md`.

pub mod brief;
pub mod day;
pub mod fit;
pub mod goals;
pub mod hub_trial;
pub mod misses;
pub mod places;
pub mod plan;
pub mod reminders;
pub mod ritual;
pub mod rituals;
pub mod view;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use chrono_tz::Tz;

/// An instant as `HH:MM` in `tz`.
pub(crate) fn hm(t: DateTime<Utc>, tz: Tz) -> String {
    t.with_timezone(&tz).format("%H:%M").to_string()
}

/// The last day of the month before `date`'s.
pub(crate) fn last_month_end(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date) - Duration::days(1)
}
