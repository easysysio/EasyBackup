//! Deleting old snapshots, by rules that administrators set.
//!
//! Without rules nothing is ever deleted. With them, the server goes through the
//! snapshots once a day. They decide by the time in a snapshot's id, which the
//! server gave it, and never by `created_at`, which the machine claims: malware
//! on one could otherwise send backups "from" the coming weeks, and have the
//! server delete every good one to make room.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use easybackup_core::manifest::SnapshotSummary;
use easybackup_core::protocol::Retention;
use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

use crate::store::{Store, StoreError};

/// Not right after a start, so that somebody who notices a mistake can undo it.
const FIRST_RUN: Duration = Duration::from_secs(60 * 60);
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// Everything this recent is kept, however often a machine backs up.
const RECENT: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// Applies the rules once a day, for as long as the process lives.
pub fn run_daily(store: Arc<Store>) {
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_RUN);
        loop {
            if let Err(error) = clean_up(&store) {
                tracing::error!(%error, "could not delete old snapshots");
            }
            std::thread::sleep(EVERY);
        }
    });
}

/// Frees what earlier runs left behind, then deletes the snapshots that are due.
///
/// In this order, a deleted snapshot's data stays for another day, and somebody
/// who is restoring it can finish.
pub fn clean_up(store: &Store) -> Result<(), StoreError> {
    match store.collect_garbage() {
        Ok(report) => tracing::info!(
            removed = report.removed_objects,
            freed_bytes = report.freed_bytes,
            "daily garbage collection finished"
        ),
        Err(error) => tracing::error!(%error, "daily garbage collection failed"),
    }
    let (due, _) = store.due(&store.retention()?)?;
    for (repo, id) in due {
        match store.delete_snapshot(&repo, &id) {
            Ok(()) => tracing::info!(repo, snapshot = id, "old snapshot deleted"),
            // By an administrator, a moment ago.
            Err(StoreError::NotFound(_)) => {}
            Err(error) => tracing::error!(repo, snapshot = id, %error, "could not delete it"),
        }
    }
    Ok(())
}

/// The ids of those `snapshots` of one repository that `keep` does not cover.
///
/// Each folder of each machine counts for itself, and so does each file that is
/// backed up on its own. The rules count days, weeks
/// and months that have a snapshot, and keep the last one of each. A machine
/// that stopped backing up therefore keeps what it has.
pub fn due(
    snapshots: &[SnapshotSummary],
    keep: Retention,
    now: Timestamp,
    zone: &TimeZone,
) -> Vec<String> {
    type Source<'a> = (&'a str, &'a str, Option<&'a str>);
    let mut folders: HashMap<Source, Vec<(Timestamp, &str)>> = HashMap::new();
    for snapshot in snapshots {
        // One without a time in its id is not the server's to judge.
        if let Some(time) = time_of(&snapshot.id) {
            folders
                .entry((&snapshot.hostname, &snapshot.root, snapshot.file.as_deref()))
                .or_default()
                .push((time, &snapshot.id));
        }
    }

    let mut due = Vec::new();
    for mut taken in folders.into_values() {
        taken.sort_unstable_by(|a, b| b.cmp(a));
        let days: Vec<Date> =
            taken.iter().map(|(time, _)| time.to_zoned(zone.clone()).date()).collect();
        let mut kept = HashSet::new();
        kept.extend(last_of_each(&days, keep.daily, |day| (day.year(), day.day_of_year())));
        kept.extend(last_of_each(&days, keep.weekly, |day| {
            let week = day.iso_week_date();
            (week.year(), i16::from(week.week()))
        }));
        kept.extend(last_of_each(&days, keep.monthly, |day| (day.year(), i16::from(day.month()))));
        due.extend(taken.iter().enumerate().filter_map(|(index, (time, id))| {
            let recent = now.duration_since(*time) < RECENT;
            (!recent && !kept.contains(&index)).then(|| id.to_string())
        }));
    }
    due
}

/// The first index of each of the first `count` periods in `days`, newest first.
fn last_of_each(days: &[Date], count: u32, period: impl Fn(Date) -> (i16, i16)) -> Vec<usize> {
    let mut previous = None;
    let mut found = Vec::new();
    for (index, day) in days.iter().enumerate() {
        if found.len() >= count as usize {
            break;
        }
        let this = Some(period(*day));
        if this != previous {
            found.push(index);
            previous = this;
        }
    }
    found
}

/// When the server stored a snapshot, from the id it gave it.
pub(crate) fn time_of(id: &str) -> Option<Timestamp> {
    let (stamp, _) = id.split_once('-')?;
    let time = DateTime::strptime("%Y%m%dT%H%M%SZ", stamp).ok()?;
    Some(time.to_zoned(TimeZone::UTC).ok()?.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use easybackup_core::manifest::Stats;

    const KEEP: Retention = Retention { daily: 7, weekly: 4, monthly: 6 };

    fn taken(root: &str, time: &str, number: usize) -> SnapshotSummary {
        let time: Timestamp = time.parse().unwrap();
        SnapshotSummary {
            id: format!("{}-{number:010}", time.strftime("%Y%m%dT%H%M%SZ")),
            repo: "laptop".into(),
            hostname: "laptop".into(),
            root: root.into(),
            file: None,
            created_at: time.to_string(),
            tags: vec![],
            stats: Stats::default(),
        }
    }

    /// One snapshot a day at 02:00, the last of them on 2026-12-29.
    fn daily(root: &str, days: i64) -> Vec<SnapshotSummary> {
        let last: Timestamp = "2026-12-29T02:00:00Z".parse().unwrap();
        (0..days)
            .map(|day| {
                let time = last - jiff::SignedDuration::from_hours(24 * day);
                taken(root, &time.to_string(), 0)
            })
            .collect()
    }

    fn left(snapshots: &[SnapshotSummary], keep: Retention, now: &str) -> Vec<String> {
        let due = due(snapshots, keep, now.parse().unwrap(), &TimeZone::UTC);
        let mut left: Vec<String> = snapshots
            .iter()
            .filter(|snapshot| !due.contains(&snapshot.id))
            .map(|snapshot| snapshot.id[..8].to_string())
            .collect();
        left.sort();
        left
    }

    #[test]
    fn a_year_of_daily_backups_shrinks_to_days_weeks_and_months() {
        assert_eq!(
            left(&daily("/data", 365), KEEP, "2026-12-29T12:00:00Z"),
            [
                // The last of each month before.
                "20260731", "20260831", "20260930", "20261031", "20261130",
                // The last of each week before: Sundays.
                "20261213", "20261220", // The last seven days.
                "20261223", "20261224", "20261225", "20261226", "20261227", "20261228", "20261229",
            ]
        );
    }

    #[test]
    fn running_every_day_ends_with_the_same_as_running_once() {
        let all = daily("/data", 365);
        let mut kept: Vec<SnapshotSummary> = Vec::new();
        for snapshot in all.iter().rev() {
            kept.push(snapshot.clone());
            let now = time_of(&snapshot.id).unwrap() + jiff::SignedDuration::from_hours(10);
            let due = due(&kept, KEEP, now, &TimeZone::UTC);
            kept.retain(|snapshot| !due.contains(&snapshot.id));
        }
        let mut days: Vec<&str> = kept.iter().map(|snapshot| &snapshot.id[..8]).collect();
        days.sort_unstable();
        assert_eq!(days, left(&all, KEEP, "2026-12-29T12:00:00Z"));
    }

    #[test]
    fn a_machine_that_stopped_backing_up_keeps_its_backups() {
        let snapshots = daily("/data", 3);
        assert_eq!(left(&snapshots, KEEP, "2036-01-01T00:00:00Z").len(), 3);
    }

    #[test]
    fn each_folder_counts_for_itself() {
        let mut snapshots = daily("/documents", 30);
        snapshots.push(taken("/photos", "2020-01-01T00:00:00Z", 1));
        let keep = Retention { daily: 1, weekly: 0, monthly: 0 };
        assert_eq!(left(&snapshots, keep, "2026-12-29T12:00:00Z"), ["20200101", "20261229"]);
    }

    #[test]
    fn the_last_day_is_kept_whole() {
        let snapshots: Vec<_> = (0..48)
            .map(|hour| {
                let time = "2026-12-29T12:00:00Z".parse::<Timestamp>().unwrap()
                    - jiff::SignedDuration::from_hours(hour);
                taken("/data", &time.to_string(), hour as usize)
            })
            .collect();
        let left = left(&snapshots, KEEP, "2026-12-29T12:30:00Z");
        // 24 of them, and the last ones of the two days that are not covered.
        assert_eq!(left.len(), 25, "{left:?}");
    }

    #[test]
    fn dates_that_a_machine_makes_up_push_nothing_out() {
        let mut snapshots = daily("/data", 7);
        for day in 1..=28 {
            let mut fake = taken("/data", "2026-12-29T03:00:00Z", day);
            fake.created_at = format!("2027-02-{day:02}T00:00:00Z");
            snapshots.push(fake);
        }
        let due = due(&snapshots, KEEP, "2027-01-02T00:00:00Z".parse().unwrap(), &TimeZone::UTC);
        // The good ones of the days before are all still there.
        assert!(due.iter().all(|id| id.starts_with("20261229")), "{due:?}");
    }

    #[test]
    fn an_id_without_a_time_is_left_alone() {
        let mut snapshots = daily("/data", 30);
        snapshots[29].id = "imported".into();
        let due = due(&snapshots, KEEP, "2026-12-29T12:00:00Z".parse().unwrap(), &TimeZone::UTC);
        assert!(!due.contains(&"imported".to_string()));
        assert!(time_of(&easybackup_core::util::new_snapshot_id()).is_some());
    }
}
