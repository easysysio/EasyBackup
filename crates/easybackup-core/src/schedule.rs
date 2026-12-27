//! When a backup job runs, written the way a person would say it.
//!
//! ```text
//! every 30m | every 6h | every 2d | hourly
//! daily 02:00
//! weekly sun 03:00 | weekly mon,wed,fri 18:30 | weekdays 18:00
//! manual
//! ```
//!
//! Clock times are local to the machine and follow daylight saving changes.

use std::fmt;
use std::str::FromStr;

use jiff::civil::{Time, Weekday};
use jiff::{SignedDuration, ToSpan, Zoned};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const MINUTES_PER_HOUR: u32 = 60;
const MINUTES_PER_DAY: u32 = 24 * 60;
/// A year; anything longer is a typing mistake.
const MAX_INTERVAL_MINUTES: u32 = 366 * MINUTES_PER_DAY;

const DAYS: [(Weekday, &str, &str); 7] = [
    (Weekday::Monday, "mon", "monday"),
    (Weekday::Tuesday, "tue", "tuesday"),
    (Weekday::Wednesday, "wed", "wednesday"),
    (Weekday::Thursday, "thu", "thursday"),
    (Weekday::Friday, "fri", "friday"),
    (Weekday::Saturday, "sat", "saturday"),
    (Weekday::Sunday, "sun", "sunday"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Schedule {
    /// Only when somebody starts it.
    Manual,
    /// A fixed time after the previous run started.
    Every {
        minutes: u32,
    },
    Daily {
        at: Time,
    },
    /// `days` is never empty, and in Monday-first order.
    Weekly {
        days: Vec<Weekday>,
        at: Time,
    },
}

impl Schedule {
    /// The first run strictly after `after`, or `None` if it never runs by itself.
    pub fn next_after(&self, after: &Zoned) -> Result<Option<Zoned>> {
        let out_of_range = |e: jiff::Error| Error::other(format!("schedule out of range: {e}"));
        let next = match self {
            Schedule::Manual => return Ok(None),
            Schedule::Every { minutes } => after
                .checked_add(SignedDuration::from_mins(i64::from(*minutes)))
                .map_err(out_of_range),
            Schedule::Daily { at } => next_clock_time(after, *at, |_| true).map_err(out_of_range),
            Schedule::Weekly { days, at } => {
                next_clock_time(after, *at, |day| days.contains(&day)).map_err(out_of_range)
            }
        };
        next.map(Some)
    }
}

fn next_clock_time(
    after: &Zoned,
    at: Time,
    runs_on: impl Fn(Weekday) -> bool,
) -> std::result::Result<Zoned, jiff::Error> {
    let mut date = after.date();
    loop {
        if runs_on(date.weekday()) {
            // A time skipped by a daylight saving change runs just after the gap.
            let candidate = date.to_datetime(at).to_zoned(after.time_zone().clone())?;
            if candidate > *after {
                return Ok(candidate);
            }
        }
        date = date.checked_add(1.day())?;
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Schedule::Manual => f.write_str("manual"),
            Schedule::Every { minutes } if minutes % MINUTES_PER_DAY == 0 => {
                write!(f, "every {}d", minutes / MINUTES_PER_DAY)
            }
            Schedule::Every { minutes } if minutes % MINUTES_PER_HOUR == 0 => {
                write!(f, "every {}h", minutes / MINUTES_PER_HOUR)
            }
            Schedule::Every { minutes } => write!(f, "every {minutes}m"),
            Schedule::Daily { at } => write!(f, "daily {}", at.strftime("%H:%M")),
            Schedule::Weekly { days, at } => {
                let names: Vec<&str> = DAYS
                    .iter()
                    .filter(|(day, ..)| days.contains(day))
                    .map(|(_, short, _)| *short)
                    .collect();
                write!(f, "weekly {} {}", names.join(","), at.strftime("%H:%M"))
            }
        }
    }
}

impl FromStr for Schedule {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let lower = text.trim().to_ascii_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        let parsed = match words.as_slice() {
            ["manual"] => Some(Schedule::Manual),
            ["hourly"] => Some(Schedule::Every { minutes: MINUTES_PER_HOUR }),
            ["every", interval] => {
                parse_interval(interval).map(|minutes| Schedule::Every { minutes })
            }
            ["daily", at] => parse_time(at).map(|at| Schedule::Daily { at }),
            ["weekdays", at] => parse_time(at).map(|at| Schedule::Weekly {
                days: DAYS[..5].iter().map(|(day, ..)| *day).collect(),
                at,
            }),
            ["weekly", days, at] => {
                parse_days(days).zip(parse_time(at)).map(|(days, at)| Schedule::Weekly { days, at })
            }
            _ => None,
        };
        parsed.ok_or_else(|| {
            Error::Config(format!(
                "`{}` is not a schedule; try `every 6h`, `daily 02:00`, `weekdays 18:00`, \
                 `weekly mon,thu 02:00` or `manual`",
                text.trim()
            ))
        })
    }
}

fn parse_interval(text: &str) -> Option<u32> {
    let unit = match text.chars().last()? {
        'm' => 1,
        'h' => MINUTES_PER_HOUR,
        'd' => MINUTES_PER_DAY,
        _ => return None,
    };
    let count: u32 = text[..text.len() - 1].parse().ok()?;
    let minutes = count.checked_mul(unit)?;
    (1..=MAX_INTERVAL_MINUTES).contains(&minutes).then_some(minutes)
}

fn parse_time(text: &str) -> Option<Time> {
    let (hour, minute) = text.split_once(':')?;
    if minute.len() != 2 {
        return None;
    }
    Time::new(hour.parse().ok()?, minute.parse().ok()?, 0, 0).ok()
}

fn parse_days(text: &str) -> Option<Vec<Weekday>> {
    let wanted: Vec<Weekday> = text
        .split(',')
        .map(|name| {
            DAYS.iter().find(|(_, short, long)| name == *short || name == *long).map(|d| d.0)
        })
        .collect::<Option<_>>()?;
    Some(DAYS.iter().map(|(day, ..)| *day).filter(|day| wanted.contains(day)).collect())
}

impl TryFrom<String> for Schedule {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<Schedule> for String {
    fn from(schedule: Schedule) -> Self {
        schedule.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(schedule: &str, after: &str) -> String {
        let after: Zoned = after.parse().unwrap();
        let next = schedule.parse::<Schedule>().unwrap().next_after(&after).unwrap().unwrap();
        next.strftime("%Y-%m-%dT%H:%M%:z").to_string()
    }

    #[test]
    fn schedules_round_trip_through_text() {
        for (written, canonical) in [
            ("Manual", "manual"),
            ("hourly", "every 1h"),
            ("every 90m", "every 90m"),
            ("Every 48h", "every 2d"),
            ("daily 2:05", "daily 02:05"),
            ("weekly Sunday 03:00", "weekly sun 03:00"),
            ("weekly fri,mon,fri 18:30", "weekly mon,fri 18:30"),
            ("weekdays 18:00", "weekly mon,tue,wed,thu,fri 18:00"),
        ] {
            let schedule: Schedule = written.parse().unwrap();
            assert_eq!(schedule.to_string(), canonical);
            assert_eq!(canonical.parse::<Schedule>().unwrap(), schedule);
        }
    }

    #[test]
    fn nonsense_is_rejected() {
        for bad in [
            "",
            "daily",
            "daily 25:00",
            "daily 02:60",
            "daily 2",
            "every 0h",
            "every h",
            "every 5",
            "every -5m",
            "every 999999999d",
            "every 5é",
            "weekly 02:00",
            "weekly someday 02:00",
            "weekly mon, 02:00",
            "0 2 * * *",
        ] {
            assert!(bad.parse::<Schedule>().is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn clock_schedules_pick_the_next_matching_day() {
        // 2026-12-26 is a Saturday.
        assert_eq!(next("daily 02:00", "2026-12-26T01:59[UTC]"), "2026-12-26T02:00+00:00");
        assert_eq!(next("daily 02:00", "2026-12-26T02:00[UTC]"), "2026-12-27T02:00+00:00");
        assert_eq!(next("weekdays 18:00", "2026-12-26T10:00[UTC]"), "2026-12-28T18:00+00:00");
        assert_eq!(next("weekly sat 09:00", "2026-12-26T10:00[UTC]"), "2027-01-02T09:00+00:00");
        assert_eq!(next("every 6h", "2026-12-26T22:30[UTC]"), "2026-12-27T04:30+00:00");
    }

    #[test]
    fn daylight_saving_changes_neither_skip_nor_repeat_a_day() {
        // 02:30 does not exist on the morning clocks go forward.
        let zone = "[America/New_York]";
        assert_eq!(
            next("daily 02:30", &format!("2026-03-07T12:00{zone}")),
            "2026-03-08T03:30-04:00"
        );
        // 01:30 happens twice when they go back; the second is not a new run.
        assert_eq!(
            next("daily 01:30", &format!("2026-11-01T01:30-04:00{zone}")),
            "2026-11-02T01:30-05:00"
        );
    }
}
