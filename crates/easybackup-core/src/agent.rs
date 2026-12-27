//! Running backup jobs on schedule.
//!
//! The agent is a loop, not a timer: every few seconds it compares the clock
//! with what each job last did. That way a laptop that was asleep or switched
//! off at 02:00 catches up when it wakes, and edits to the config file take
//! effect without a restart.
//!
//! It shares three files with the commands and the window, all beside the
//! config file: the state (what each job last did), a lock held while a job
//! runs, and a lock held for as long as an agent is alive.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp, Zoned};
use serde::{Deserialize, Serialize};

use crate::backup::{self, BackupOptions, BackupOutcome, Progress};
use crate::config::{BackupJob, ClientConfig};
use crate::error::{Error, IoContext, Result};
use crate::pattern::PatternSet;
use crate::schedule::Schedule;
use crate::util::format_bytes;

/// How often the agent looks at the clock and the config file.
const TICK: Duration = Duration::from_secs(15);

/// A failed job is retried after 5 minutes, then 10, 20, 40 and every hour.
const FIRST_RETRY_MINUTES: i64 = 5;
const LAST_RETRY_MINUTES: i64 = 60;

/// The log is started afresh past this size, keeping one older file.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// Where one client's config, state, locks and log live.
#[derive(Debug, Clone)]
pub struct ClientFiles {
    pub config: PathBuf,
}

impl ClientFiles {
    pub fn new(config: impl Into<PathBuf>) -> Self {
        Self { config: config.into() }
    }

    fn state(&self) -> PathBuf {
        self.config.with_extension("state.json")
    }

    fn run_lock(&self) -> PathBuf {
        self.config.with_extension("run.lock")
    }

    fn agent_lock(&self) -> PathBuf {
        self.config.with_extension("agent.lock")
    }

    pub fn log(&self) -> PathBuf {
        self.config.with_extension("agent.log")
    }
}

/// What a job did the last time it ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobStatus {
    /// What was backed up; a job pointed somewhere else starts over.
    pub path: PathBuf,
    pub last_started: Option<Timestamp>,
    pub last_success: Option<Timestamp>,
    pub last_snapshot: Option<String>,
    /// Set when the last run failed.
    pub last_error: Option<String>,
    /// Failures since the last success.
    pub failures: u32,
    /// Paths the last successful run had to skip.
    pub skipped: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    jobs: BTreeMap<String, JobStatus>,
}

impl State {
    /// Unreadable state is treated as none: the worst outcome is a backup that
    /// runs sooner than it had to.
    pub fn load(files: &ClientFiles) -> Self {
        std::fs::read(files.state())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, files: &ClientFiles) -> Result<()> {
        let path = files.state();
        crate::util::write_private(&path, &serde_json::to_vec_pretty(self)?)
            .path_context("write", &path)
    }

    pub fn status(&self, job: &BackupJob) -> JobStatus {
        match self.jobs.get(&job.name) {
            Some(status) if status.path == job.path => status.clone(),
            _ => JobStatus { path: job.path.clone(), ..JobStatus::default() },
        }
    }
}

/// When the agent will next run `job`: `None` if it is paused or only started
/// by hand, and a time that is not after `now` if it is due.
pub fn next_run(job: &BackupJob, status: &JobStatus, now: &Zoned) -> Result<Option<Zoned>> {
    if job.paused || job.schedule == Schedule::Manual {
        return Ok(None);
    }
    // Never run, or run "in the future" because the clock was wrong: now is best.
    let Some(last) = status.last_started.filter(|last| *last <= now.timestamp()) else {
        return Ok(Some(now.clone()));
    };
    let last = last.to_zoned(now.time_zone().clone());
    let Some(scheduled) = job.schedule.next_after(&last)? else { return Ok(None) };
    if status.failures == 0 {
        return Ok(Some(scheduled));
    }

    let doublings = (status.failures - 1).min(10);
    let delay = (FIRST_RETRY_MINUTES << doublings).min(LAST_RETRY_MINUTES);
    let retry = last
        .checked_add(SignedDuration::from_mins(delay))
        .map_err(|e| Error::other(format!("could not schedule a retry: {e}")))?;
    Ok(Some(scheduled.min(retry)))
}

/// [`next_run`] for people to read.
pub fn describe_next_run(job: &BackupJob, status: &JobStatus, now: &Zoned) -> Result<String> {
    Ok(match next_run(job, status, now)? {
        None if job.paused => "paused".into(),
        None => "when started".into(),
        Some(at) if at <= *now => "now".into(),
        Some(at) => at.strftime("%Y-%m-%d %H:%M").to_string(),
    })
}

/// Runs one job now and records how it went.
///
/// Fails without recording anything if another job is running, from the agent
/// or anywhere else that uses the same config file.
pub fn run_job(
    files: &ClientFiles,
    name: &str,
    progress: &mut dyn FnMut(Progress),
) -> Result<BackupOutcome> {
    let config = ClientConfig::load_at(&files.config)?;
    let job = config.job(name)?;
    let _lock = lock(&files.run_lock())?
        .ok_or_else(|| Error::other("another backup job is running on this machine"))?;

    let mut state = State::load(files);
    let mut status = state.status(job);
    status.last_started = Some(Timestamp::now());

    let result = execute(&config, job, progress);
    match &result {
        Ok(outcome) => {
            status.last_success = Some(Timestamp::now());
            status.last_snapshot = Some(outcome.summary.id.clone());
            status.last_error = None;
            status.failures = 0;
            status.skipped = outcome.warnings.len();
        }
        Err(error) => {
            status.last_error = Some(error.to_string());
            status.failures = status.failures.saturating_add(1);
        }
    }
    state.jobs.insert(job.name.clone(), status);
    // Forget jobs that no longer exist while the lock is held.
    state.jobs.retain(|name, _| config.job(name).is_ok());
    match state.save(files) {
        Err(error) if result.is_ok() => Err(error),
        _ => result,
    }
}

fn execute(
    config: &ClientConfig,
    job: &BackupJob,
    progress: &mut dyn FnMut(Progress),
) -> Result<BackupOutcome> {
    job.validate()?;
    let mut options = BackupOptions::new(config.resolve_repo(job.repo.as_deref())?, &job.path);
    options.excludes = PatternSet::new(config.excludes.iter().chain(&job.excludes).cloned());
    options.tags = vec![job.name.clone()];
    options.tags.extend(job.tags.iter().filter(|tag| **tag != job.name).cloned());
    backup::backup(&config.client()?, &options, progress)
}

/// True while an agent for this config file is alive.
pub fn is_running(files: &ClientFiles) -> bool {
    matches!(lock(&files.agent_lock()), Ok(None))
}

/// Runs jobs as they fall due, until the process is stopped.
///
/// Being killed is fine at any moment: chunks already uploaded are found again
/// by the next run, and a job is only recorded once it has finished.
pub fn run(files: &ClientFiles, log: &mut Log) -> Result<()> {
    if let Some(parent) = files.config.parent() {
        std::fs::create_dir_all(parent).path_context("create", parent)?;
    }
    let _lock = lock(&files.agent_lock())?
        .ok_or_else(|| Error::other("an agent is already running for this config file"))?;

    log.line(&format!("agent {} started, using {}", crate::VERSION, files.config.display()));
    let mut last_problem = None;
    loop {
        match run_due(files, log) {
            // Something ran, which took time: look again straight away.
            Ok(true) => {
                last_problem = None;
                continue;
            }
            Ok(false) => last_problem = None,
            Err(error) => {
                // The same broken config every few seconds is worth one line.
                let problem = error.to_string();
                if last_problem.as_ref() != Some(&problem) {
                    log.line(&format!("cannot run jobs: {problem}"));
                    last_problem = Some(problem);
                }
            }
        }
        std::thread::sleep(TICK);
    }
}

/// Runs the most overdue job, if any is due.
///
/// An error means the agent itself is stuck, not that a backup failed: failed
/// backups are recorded and retried later.
pub fn run_due(files: &ClientFiles, log: &mut Log) -> Result<bool> {
    let config = ClientConfig::load_at(&files.config)?;
    let state = State::load(files);
    let now = Zoned::now();

    let mut due: Option<(Zoned, &BackupJob)> = None;
    for job in &config.jobs {
        if let Some(at) = next_run(job, &state.status(job), &now)?
            && at <= now
            && due.as_ref().is_none_or(|(earliest, _)| at < *earliest)
        {
            due = Some((at, job));
        }
    }
    let Some((_, job)) = due else { return Ok(false) };
    // Someone is running a job by hand; ours is still due when they finish.
    if lock(&files.run_lock())?.is_none() {
        return Ok(false);
    }

    let before = state.status(job);
    log.line(&format!("{}: backing up {}", job.name, job.path.display()));
    match run_job(files, &job.name, &mut |_| {}) {
        Ok(outcome) => {
            let stats = &outcome.summary.stats;
            log.line(&format!(
                "{}: stored {} ({} files, {}, {} uploaded)",
                job.name,
                outcome.summary.id,
                stats.files,
                format_bytes(stats.total_bytes),
                format_bytes(stats.uploaded_bytes)
            ));
            for warning in &outcome.warnings {
                log.line(&format!("{}: {warning}", job.name));
            }
        }
        Err(error) => log.line(&format!("{}: FAILED: {error}", job.name)),
    }

    // If the run could not be recorded (a full disk, say), the job still looks
    // due. Report that as being stuck, so the caller waits instead of spinning.
    if State::load(files).status(job) == before {
        return Err(Error::other(format!(
            "could not record the result of `{}` in {}",
            job.name,
            files.state().display()
        )));
    }
    Ok(true)
}

/// Takes an exclusive lock, released when the file is dropped or the process
/// ends in any way. `None` means somebody else holds it.
fn lock(path: &Path) -> Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .path_context("open the lock file", path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error).path_context("lock", path),
    }
}

/// Where the agent reports what it does.
#[derive(Debug)]
pub enum Log {
    /// Standard error, for a terminal or a service manager that collects it.
    Stderr,
    File(PathBuf),
}

impl Log {
    pub fn line(&mut self, message: &str) {
        let line = format!("{} {message}\n", Zoned::now().strftime("%Y-%m-%d %H:%M:%S"));
        // Nothing useful can be done when logging fails, and backups matter more.
        let _ = match self {
            Log::Stderr => std::io::stderr().write_all(line.as_bytes()),
            Log::File(path) => append(path, line.as_bytes()),
        };
    }
}

fn append(path: &Path, line: &[u8]) -> std::io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        std::fs::rename(path, path.with_extension("log.old"))?;
    }
    let mut options = File::options();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Zoned {
        format!("{text}[UTC]").parse().unwrap()
    }

    fn job(schedule: &str) -> BackupJob {
        BackupJob::new("docs", std::env::temp_dir(), schedule.parse().unwrap())
    }

    fn ran(started: &str, failures: u32) -> JobStatus {
        JobStatus { last_started: Some(at(started).timestamp()), failures, ..JobStatus::default() }
    }

    #[test]
    fn a_job_that_never_ran_is_due_at_once() {
        let now = at("2026-12-26T10:00");
        assert_eq!(next_run(&job("daily 02:00"), &JobStatus::default(), &now).unwrap(), Some(now));
    }

    #[test]
    fn a_run_missed_while_the_machine_was_off_is_still_due() {
        let now = at("2026-12-26T10:00");
        let status = ran("2026-12-23T02:00", 0);
        let next = next_run(&job("daily 02:00"), &status, &now).unwrap().unwrap();
        assert!(next <= now, "{next} should be overdue");
        // Once it has caught up, it is back on schedule rather than running thrice.
        let next = next_run(&job("daily 02:00"), &ran("2026-12-26T10:00", 0), &now);
        assert_eq!(next.unwrap(), Some(at("2026-12-27T02:00")));
    }

    #[test]
    fn failures_are_retried_with_growing_patience() {
        let now = at("2026-12-26T02:00");
        for (failures, expected) in
            [(1, "02:05"), (2, "02:10"), (4, "02:40"), (5, "03:00"), (u32::MAX, "03:00")]
        {
            let next = next_run(&job("daily 02:00"), &ran("2026-12-26T02:00", failures), &now);
            assert_eq!(next.unwrap(), Some(at(&format!("2026-12-26T{expected}"))));
        }
        // A retry never delays a run that was scheduled sooner anyway.
        let next = next_run(&job("every 1m"), &ran("2026-12-26T02:00", 3), &now);
        assert_eq!(next.unwrap(), Some(at("2026-12-26T02:01")));
    }

    #[test]
    fn paused_jobs_never_run_and_a_wrong_clock_does_not_block_others() {
        let now = at("2026-12-26T10:00");
        let paused = BackupJob { paused: true, ..job("every 1m") };
        assert_eq!(next_run(&paused, &JobStatus::default(), &now).unwrap(), None);
        // Neither do manual ones, not even to retry a failure.
        for status in [JobStatus::default(), ran("2026-12-01T10:00", 2)] {
            assert_eq!(next_run(&job("manual"), &status, &now).unwrap(), None);
            let next = describe_next_run(&job("manual"), &status, &now).unwrap();
            assert_eq!(next, "when started");
        }
        let status = ran("2099-01-01T00:00", 0);
        assert_eq!(next_run(&job("daily 02:00"), &status, &now).unwrap(), Some(now));
    }

    #[test]
    fn status_is_dropped_when_a_job_points_somewhere_else() {
        let first = job("hourly");
        let mut state = State::default();
        let status = JobStatus { path: first.path.clone(), failures: 2, ..JobStatus::default() };
        state.jobs.insert(first.name.clone(), status);
        assert_eq!(state.status(&first).failures, 2);
        let moved = BackupJob { path: first.path.join("elsewhere"), ..first };
        assert_eq!(state.status(&moved).failures, 0);
    }

    #[test]
    fn only_one_holder_gets_a_lock() {
        let dir = tempfile::tempdir().unwrap();
        let files = ClientFiles::new(dir.path().join("config.json"));
        assert!(!is_running(&files));
        let held = lock(&files.agent_lock()).unwrap();
        assert!(held.is_some());
        assert!(is_running(&files));
        drop(held);
        assert!(!is_running(&files));
    }
}
