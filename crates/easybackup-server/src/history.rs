//! What happened on each day, for the graphs on the web page.
//!
//! Snapshots get deleted, and a backup that failed never was one, so neither can
//! tell afterwards how things went. One small file for each day does. It is only
//! ever for people to look at: nothing here decides what is kept, and a problem
//! with it is logged and never in the way of a backup.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use easybackup_core::manifest::SnapshotSummary;
use easybackup_core::protocol::{FailedJob, FailureReport, HistoryDay, RepoDay};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp, Zoned};
use serde::{Deserialize, Serialize};

use crate::store::Store;

/// How often to look whether there is something new to measure.
const MEASURE_EVERY: Duration = Duration::from_secs(10 * 60);
/// Measuring reads every manifest, so it gets at most a hundredth of the time.
const PAUSE_FACTOR: u32 = 100;
const LONGEST_PAUSE: Duration = Duration::from_secs(12 * 60 * 60);

/// A machine may have been cut off for a while before it could report.
const OLDEST_REPORT: SignedDuration = SignedDuration::from_hours(30 * 24);
/// What one repository may add to a day, whatever its machine sends.
const MAX_FAILED_JOBS: usize = 100;
const MAX_JOB_CHARS: usize = 100;
const MAX_ERROR_CHARS: usize = 500;

/// One day, as it is stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Day {
    /// What all chunks take on the disk.
    pub used_bytes: Option<u64>,
    pub repos: BTreeMap<String, RepoDay>,
    pub failures: Vec<FailedJob>,
}

impl Day {
    pub fn add_backup(&mut self, summary: &SnapshotSummary) {
        let repo = self.repos.entry(summary.repo.clone()).or_default();
        repo.backups += 1;
        repo.incomplete += u64::from(summary.stats.skipped > 0);
        repo.uploaded_bytes = repo.uploaded_bytes.saturating_add(summary.stats.uploaded_bytes);
    }

    /// A job counts once a day, however often it was tried: what matters is how
    /// many are in trouble, and the agent retries some of them every hour.
    fn add_failure(&mut self, repo: &str, report: &FailureReport, at: Timestamp) {
        let error: String = report.error.chars().take(MAX_ERROR_CHARS).collect();
        let job: String = report.job.chars().take(MAX_JOB_CHARS).collect();
        let mut known = self.failures.iter_mut().filter(|failure| failure.repo == repo);
        if let Some(failure) = known.find(|failure| failure.job == job) {
            failure.times = failure.times.saturating_add(1);
            if failure.at.parse::<Timestamp>().is_ok_and(|last| last <= at) {
                failure.at = at.to_string();
                failure.error = error;
            }
            return;
        }
        let entry = self.repos.entry(repo.to_string()).or_default();
        if entry.failed >= MAX_FAILED_JOBS as u64 {
            return;
        }
        entry.failed += 1;
        let (repo, at) = (repo.to_string(), at.to_string());
        self.failures.push(FailedJob { repo, job, error, at, times: 1 });
    }
}

/// What the chunks and backups of one repository come to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    pub used_bytes: u64,
    pub backup_bytes: u64,
}

#[derive(Debug)]
pub struct History {
    dir: PathBuf,
    /// Held while a day is changed.
    changing: Mutex<()>,
}

pub fn today() -> Date {
    Zoned::now().date()
}

impl History {
    pub fn new(root: &Path) -> Self {
        Self { dir: root.join("history"), changing: Mutex::default() }
    }

    pub fn exists(&self) -> bool {
        self.dir.exists()
    }

    /// Starts with what the snapshots that are still there can tell. All or
    /// nothing, so that a start that was cut off is made again.
    pub fn begin(&self, snapshots: &[SnapshotSummary]) -> std::io::Result<()> {
        let mut days: BTreeMap<Date, Day> = BTreeMap::new();
        for snapshot in snapshots {
            if let Some(time) = crate::retention::time_of(&snapshot.id) {
                let date = time.to_zoned(jiff::tz::TimeZone::system()).date();
                days.entry(date).or_default().add_backup(snapshot);
            }
        }
        let staging = self.dir.with_extension("new");
        match std::fs::remove_dir_all(&staging) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => std::fs::create_dir(&staging)?,
        }
        for (date, day) in days {
            std::fs::write(staging.join(file_name(date)), serde_json::to_vec(&day)?)?;
        }
        std::fs::rename(&staging, &self.dir)
    }

    pub fn change(&self, date: Date, change: impl FnOnce(&mut Day)) {
        let _guard = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut day = self.day(date);
        change(&mut day);
        if let Err(error) = self.write(date, &day) {
            tracing::warn!(dir = %self.dir.display(), %error, "could not note what happened today");
        }
    }

    pub fn note_failure(&self, repo: &str, report: &FailureReport) {
        // By how long ago it was, and not by the machine's clock, which may be wrong.
        let ago = i64::try_from(report.seconds_ago).unwrap_or(i64::MAX);
        let at = Timestamp::now() - SignedDuration::from_secs(ago).min(OLDEST_REPORT);
        let date = at.to_zoned(jiff::tz::TimeZone::system()).date();
        self.change(date, |day| day.add_failure(repo, report, at));
    }

    /// Replaces an earlier measurement of the day.
    pub fn note_sizes(&self, used_bytes: u64, sizes: &BTreeMap<String, Size>) {
        self.change(today(), |day| {
            day.used_bytes = Some(used_bytes);
            for repo in day.repos.values_mut() {
                (repo.used_bytes, repo.backup_bytes) = (None, None);
            }
            for (name, size) in sizes {
                let repo = day.repos.entry(name.clone()).or_default();
                repo.used_bytes = Some(size.used_bytes);
                repo.backup_bytes = Some(size.backup_bytes);
            }
        });
    }

    /// An empty day if nothing is known about it.
    pub fn day(&self, date: Date) -> Day {
        let path = self.dir.join(file_name(date));
        match std::fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json).unwrap_or_else(|error| {
                tracing::warn!(path = %path.display(), %error, "this day's numbers are lost");
                Day::default()
            }),
            Err(error) => {
                if error.kind() != ErrorKind::NotFound {
                    tracing::warn!(path = %path.display(), %error, "cannot read a day's numbers");
                }
                Day::default()
            }
        }
    }

    fn write(&self, date: Date, day: &Day) -> std::io::Result<()> {
        let path = self.dir.join(file_name(date));
        let staging = path.with_extension("part");
        std::fs::create_dir_all(&self.dir)?;
        let mut file = File::create(&staging)?;
        file.write_all(&serde_json::to_vec(day)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&staging, &path)
    }

    /// The latest `count` days, oldest first, today included. Only what is in
    /// repositories that `visible` accepts; the total is for `everything`.
    pub fn latest(
        &self,
        count: u32,
        everything: bool,
        visible: impl Fn(&str) -> bool,
    ) -> easybackup_core::protocol::History {
        let mut history = easybackup_core::protocol::History::default();
        let mut date = today();
        for _ in 0..count {
            let mut day = self.day(date);
            day.repos.retain(|repo, _| visible(repo));
            day.failures.retain(|failure| visible(&failure.repo));
            history.failures.extend(day.failures);
            history.days.push(HistoryDay {
                date: date.to_string(),
                used_bytes: day.used_bytes.filter(|_| everything),
                repos: day.repos,
            });
            let Ok(before) = date.yesterday() else { break };
            date = before;
        }
        history.days.reverse();
        history
            .failures
            .sort_by_cached_key(|failure| std::cmp::Reverse(failure.at.parse::<Timestamp>().ok()));
        history
    }
}

fn file_name(date: Date) -> String {
    format!("{date}.json")
}

/// Measures how much space each repository takes, now and whenever something has
/// changed, and at least once a day, for as long as the process lives.
pub fn keep_measuring(store: Arc<Store>) {
    std::thread::spawn(move || {
        loop {
            let started = Instant::now();
            if let Err(error) = store.measure() {
                tracing::warn!(%error, "could not measure how much space is used");
            }
            let mut pause = (started.elapsed() * PAUSE_FACTOR).clamp(MEASURE_EVERY, LONGEST_PAUSE);
            loop {
                std::thread::sleep(pause);
                if store.has_changed() {
                    break;
                }
                pause = MEASURE_EVERY;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(job: &str, error: &str, seconds_ago: u64) -> FailureReport {
        FailureReport { job: job.into(), error: error.into(), seconds_ago }
    }

    #[test]
    fn a_job_that_keeps_failing_counts_once_a_day() {
        let mut day = Day::default();
        let now = Timestamp::now();
        let ago = |minutes| now - SignedDuration::from_mins(minutes);
        day.add_failure("laptop", &report("docs", "no network", 0), ago(9));
        day.add_failure("laptop", &report("docs", "disk full", 0), ago(1));
        // Reported late, so the newer one still says what is wrong.
        day.add_failure("laptop", &report("docs", "older", 0), ago(5));
        day.add_failure("laptop", &report("photos", "no such folder", 0), now);
        day.add_failure("desktop", &report("docs", "no network", 0), now);

        assert_eq!((day.repos["laptop"].failed, day.repos["desktop"].failed), (2, 1));
        assert_eq!((day.failures[0].times, day.failures[0].error.as_str()), (3, "disk full"));
        assert_eq!(day.failures[0].at, ago(1).to_string());
    }

    #[test]
    fn a_machine_cannot_fill_the_disk_with_failures() {
        let mut day = Day::default();
        for job in 0..200 {
            day.add_failure(
                "laptop",
                &report(&job.to_string(), &"é".repeat(9000), 0),
                Timestamp::now(),
            );
        }
        assert_eq!((day.failures.len(), day.repos["laptop"].failed), (100, 100));
        assert_eq!(day.failures[0].error.chars().count(), MAX_ERROR_CHARS);
    }

    #[test]
    fn days_are_complete_and_show_only_what_may_be_seen() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::new(dir.path());
        history.note_failure("laptop", &report("docs", "no network", 0));
        // From before anybody could have known, which is as far back as it goes.
        history.note_failure("laptop", &report("docs", "a wrong clock", u64::MAX));
        history.note_failure("desktop", &report("docs", "secret", 0));
        let sizes = BTreeMap::from([("laptop".into(), Size { used_bytes: 3, backup_bytes: 9 })]);
        history.note_sizes(5, &sizes);

        let mine = history.latest(40, false, |repo| repo == "laptop");
        assert_eq!((mine.days.len(), mine.failures.len()), (40, 2));
        assert_eq!(mine.failures[0].error, "no network", "newest first");
        let last = mine.days.last().unwrap();
        assert_eq!((last.date.clone(), last.used_bytes), (today().to_string(), None));
        assert_eq!(last.repos.keys().collect::<Vec<_>>(), ["laptop"]);
        assert_eq!(last.repos["laptop"].used_bytes, Some(3));

        let all = history.latest(1, true, |_| true);
        assert_eq!((all.days[0].used_bytes, all.days[0].repos.len()), (Some(5), 2));

        // One that is gone is not shown at its old size.
        history.note_sizes(0, &BTreeMap::new());
        assert_eq!(history.day(today()).repos["laptop"].used_bytes, None);
    }

    #[test]
    fn a_day_that_cannot_be_read_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::new(dir.path());
        history.begin(&[]).unwrap();
        std::fs::write(history.dir.join(file_name(today())), "{").unwrap();
        history.note_failure("laptop", &report("docs", "no network", 0));
        assert_eq!(history.day(today()).failures.len(), 1);
    }
}
