//! Running backup jobs on schedule.
//!
//! The agent is a loop, not a timer: every few seconds it compares the clock
//! with what each job last did. That way a laptop that was asleep or switched
//! off at 02:00 catches up when it wakes, and edits to the config file take
//! effect without a restart.
//!
//! It shares a few files with the commands and the window, all beside the
//! config file: the state (what each job last did), a lock held while a job
//! runs, a lock held for as long as an agent is alive, and on macOS whether the
//! system lets the agent read protected folders.

use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp, Zoned};
use serde::{Deserialize, Serialize};

use crate::backup::{self, BackupOptions, BackupOutcome, Progress};
use crate::config::{BackupJob, ClientConfig};
use crate::error::{Error, IoContext, Result};
use crate::pattern::PatternSet;
use crate::privacy;
use crate::protocol::FailureReport;
use crate::schedule::Schedule;
use crate::util::format_bytes;

/// How often the agent looks at the clock and the config file.
const TICK: Duration = Duration::from_secs(15);

/// A failed job is retried after 5 minutes, then 10, 20, 40 and every hour.
const FIRST_RETRY_MINUTES: i64 = 5;
const LAST_RETRY_MINUTES: i64 = 60;

/// The log is started afresh past this size, keeping one older file.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// How often to look whether macOS still refuses protected folders.
const ACCESS_CHECK: Duration = Duration::from_secs(30);

/// How many failures to keep for a server that is away.
const MAX_UNREPORTED: usize = 50;
/// The server does not take more of an error than this either.
const MAX_ERROR_CHARS: usize = 500;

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

    fn access(&self) -> PathBuf {
        self.config.with_extension("access.json")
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
    /// When that run ended, one way or the other.
    pub last_finished: Option<Timestamp>,
    pub last_success: Option<Timestamp>,
    pub last_snapshot: Option<String>,
    /// Set when the last run failed.
    pub last_error: Option<String>,
    /// Failures since the last success.
    pub failures: u32,
    /// Paths the last successful run had to skip.
    pub skipped: usize,
    /// Set while it runs, and still set if it was cut off.
    pub running: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    jobs: BTreeMap<String, JobStatus>,
    /// Failures that the server has not heard of, oldest first.
    unreported: Vec<Failure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Failure {
    repo: String,
    job: String,
    at: Timestamp,
    error: String,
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
    // The same goes for a run that was cut off.
    let last = status.last_started.filter(|last| *last <= now.timestamp() && !status.running);
    let Some(last) = last else {
        return Ok(Some(now.clone()));
    };
    // A run that failed after hours still gets a break before the next one.
    let ended = status.last_finished.filter(|end| *end <= now.timestamp()).unwrap_or(last);
    let ended = ended.max(last).to_zoned(now.time_zone().clone());
    let last = last.to_zoned(now.time_zone().clone());
    let Some(scheduled) = job.schedule.next_after(&last)? else { return Ok(None) };
    if status.failures == 0 {
        return Ok(Some(scheduled));
    }

    let doublings = (status.failures - 1).min(10);
    let delay = (FIRST_RETRY_MINUTES << doublings).min(LAST_RETRY_MINUTES);
    let retry = ended
        .checked_add(SignedDuration::from_mins(delay))
        .map_err(|e| Error::other(format!("could not schedule a retry: {e}")))?;
    Ok(Some(if scheduled > ended { scheduled.min(retry) } else { retry }))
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
/// or anywhere else that uses the same config file. Nor does it start if that
/// cannot be recorded, or a full disk here would have the agent make the same
/// backup again and again.
pub fn run_job(
    files: &ClientFiles,
    name: &str,
    progress: &mut dyn FnMut(Progress),
) -> Result<BackupOutcome> {
    let config = ClientConfig::load_at(&files.config)?;
    let job = config.job(name)?;
    let _lock = lock_soon(&files.run_lock())?
        .ok_or_else(|| Error::other("another backup job is running on this machine"))?;

    let mut state = State::load(files);
    let mut status = state.status(job);
    status.last_started = Some(Timestamp::now());
    status.running = true;
    state.jobs.insert(job.name.clone(), status.clone());
    state.save(files)?;

    let result = execute(&config, job, progress);
    status.running = false;
    status.last_finished = Some(Timestamp::now());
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
            if let Ok(repo) = config.resolve_repo(job.repo.as_deref()) {
                let error = error.to_string().chars().take(MAX_ERROR_CHARS).collect();
                let (job, at) = (job.name.clone(), Timestamp::now());
                state.unreported.push(Failure { repo, job, at, error });
                let excess = state.unreported.len().saturating_sub(MAX_UNREPORTED);
                state.unreported.drain(..excess);
            }
        }
    }
    state.jobs.insert(job.name.clone(), status);
    // Forget jobs that no longer exist while the lock is held.
    state.jobs.retain(|name, _| config.job(name).is_ok());
    let saved = state.save(files);
    // It would only take longer to find out again that the server is away.
    let away = matches!(result, Err(Error::Transport(_)));
    if saved.is_ok() && !away && report_failures(&config, &mut state.unreported) {
        // At worst, the server hears of them twice.
        let _ = state.save(files);
    }
    match saved {
        Err(error) if result.is_ok() => Err(error),
        _ => result,
    }
}

/// Tells the server about failures, for its web page. True if any were taken off
/// the list.
fn report_failures(config: &ClientConfig, unreported: &mut Vec<Failure>) -> bool {
    if unreported.is_empty() {
        return false;
    }
    let Ok(client) = config.client() else { return false };
    let before = unreported.len();
    while let Some(failure) = unreported.first() {
        let ago = Timestamp::now().duration_since(failure.at).as_secs();
        let report = FailureReport {
            job: failure.job.clone(),
            error: failure.error.clone(),
            seconds_ago: u64::try_from(ago).unwrap_or_default(),
        };
        match client.report_failure(&failure.repo, &report) {
            Err(Error::UntrustedServer { .. }) => break,
            Err(error) if error.is_transient() => break,
            // Also if the server refuses: an older one does not know what this is.
            _ => unreported.remove(0),
        };
    }
    unreported.len() < before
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

/// Whether macOS keeps protected folders from the running agent, which only the
/// agent itself can find out. `None` if it did not say.
pub fn is_blocked(files: &ClientFiles) -> Option<bool> {
    serde_json::from_slice(&std::fs::read(files.access()).ok()?).ok()?
}

/// Keeps an eye on Full Disk Access, on macOS.
#[derive(Default)]
struct AccessWatch {
    checked: Option<Instant>,
    /// What was last recorded.
    blocked: Option<bool>,
    /// Whether a new process was refused as well when this one last looked.
    new_ones_blocked: bool,
}

impl AccessWatch {
    /// True if the agent has to start again to get access that was given since
    /// it started.
    fn look(&mut self, files: &ClientFiles, log: &mut Log) -> bool {
        if !cfg!(target_os = "macos")
            || self.checked.is_some_and(|checked| checked.elapsed() < ACCESS_CHECK)
        {
            return false;
        }
        let first = self.checked.replace(Instant::now()).is_none();
        let blocked = privacy::is_blocked();
        if first || blocked != self.blocked {
            self.blocked = blocked;
            let recorded = serde_json::to_vec(&blocked)
                .map_err(std::io::Error::from)
                .and_then(|text| crate::util::write_private(&files.access(), &text));
            if let Err(error) = recorded {
                log.line(&format!("could not record the access to protected folders: {error}"));
            }
            match blocked {
                Some(true) => log.line(
                    "macOS keeps Documents, Desktop and similar folders from the agent until \
                     EasyBackup has Full Disk Access",
                ),
                Some(false) if !first => log.line("macOS lets the agent read every folder now"),
                _ => {}
            }
        }
        let new_ones = if blocked == Some(true) { privacy::is_blocked_afresh() } else { None };
        self.restart_helps(new_ones)
    }

    /// Only if a new process used to be refused too. Starting again would
    /// otherwise change nothing, and go on for ever.
    fn restart_helps(&mut self, new_ones_blocked: Option<bool>) -> bool {
        let before = std::mem::replace(&mut self.new_ones_blocked, new_ones_blocked == Some(true));
        before && new_ones_blocked == Some(false)
    }
}

/// Runs jobs as they fall due, until the process is stopped.
///
/// Being killed is fine at any moment: chunks already uploaded are found again
/// by the next run, and a job that was cut off is due again at once.
///
/// Returns without an error only to be started again by launchd, which is what
/// keeps an agent with a log file going on macOS.
pub fn run(files: &ClientFiles, log: &mut Log) -> Result<()> {
    if let Some(parent) = files.config.parent() {
        std::fs::create_dir_all(parent).path_context("create", parent)?;
    }
    let _lock = lock_soon(&files.agent_lock())?
        .ok_or_else(|| Error::other("an agent is already running for this config file"))?;

    log.line(&format!("agent {} started, using {}", crate::VERSION, files.config.display()));
    let mut last_problem = None;
    let mut access = AccessWatch::default();
    loop {
        if access.look(files, log) {
            log.line("EasyBackup has Full Disk Access now; restarting to use it");
            if matches!(log, Log::File(_)) {
                return Ok(());
            }
        }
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
                    log.line(&format!("not running anything: {problem}"));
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

    // A job that has never run comes first: compared by when it was due, one
    // that is always late would keep it waiting for ever.
    let mut due: Option<((bool, Zoned), &BackupJob)> = None;
    let mut problem = None;
    for job in &config.jobs {
        let status = state.status(job);
        match next_run(job, &status, &now) {
            Ok(Some(at)) if at <= now => {
                let turn = (status.last_started.is_some() && !status.running, at);
                if due.as_ref().is_none_or(|(first, _)| turn < *first) {
                    due = Some((turn, job));
                }
            }
            Ok(_) => {}
            Err(error) => problem = Some(error),
        }
    }
    let Some((_, job)) = due else {
        // One schedule that makes no sense must not hold up the other jobs.
        return problem.map_or(Ok(false), Err);
    };
    // Someone is running a job by hand; ours is still due when they finish.
    if lock(&files.run_lock())?.is_none() {
        return Err(Error::other(format!("{} waits for another backup to finish", job.name)));
    }
    // Before it says that it starts, since this may go on for days.
    let probe = files.config.with_extension("state.probe");
    crate::util::write_private(&probe, &[0; 4096])
        .and_then(|()| std::fs::remove_file(&probe))
        .path_context("record backups next to", &files.config)?;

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

    // If the end could not be recorded (a full disk, say), the job still looks
    // due. Report that as being stuck, so the caller waits instead of spinning.
    let status = State::load(files).status(job);
    if status.running || status.last_started.is_none() {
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
///
/// Nobody else may even read the file: that is enough to take the lock, and so
/// to stop every backup of this machine.
fn lock(path: &Path) -> Result<Option<File>> {
    let mut options = File::options();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).path_context("open the lock file", path)?;
    #[cfg(unix)]
    {
        // Earlier versions made it readable. Failing means it is not ours.
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error).path_context("lock", path),
    }
}

/// [`lock`], but not put off by somebody who only looks whether it is taken.
fn lock_soon(path: &Path) -> Result<Option<File>> {
    for _ in 0..10 {
        if let Some(file) = lock(path)? {
            return Ok(Some(file));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(None)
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
    fn the_agent_starts_again_only_when_that_gives_it_access() {
        let mut watch = AccessWatch::default();
        assert!(!watch.restart_helps(Some(false)), "a restart has not helped before");
        assert!(!watch.restart_helps(Some(true)));
        assert!(!watch.restart_helps(None));
        assert!(!watch.restart_helps(Some(false)), "no telling what it was before");
        assert!(!watch.restart_helps(Some(true)));
        assert!(watch.restart_helps(Some(false)));
    }

    #[test]
    fn the_agent_says_whether_it_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let files = ClientFiles::new(dir.path().join("config.json"));
        assert_eq!(is_blocked(&files), None);
        let mut watch = AccessWatch::default();
        assert!(!watch.look(&files, &mut Log::File(files.log())));
        let expected = if cfg!(target_os = "macos") { privacy::is_blocked() } else { None };
        assert_eq!(is_blocked(&files), expected);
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
        // It counts from the end of the run, however long that took.
        let status = JobStatus {
            last_finished: Some(at("2026-12-26T04:00").timestamp()),
            ..ran("2026-12-26T02:00", 1)
        };
        let next = next_run(&job("hourly"), &status, &at("2026-12-26T04:00"));
        assert_eq!(next.unwrap(), Some(at("2026-12-26T04:05")));
    }

    #[test]
    fn a_run_that_was_cut_off_is_due_again() {
        let now = at("2026-12-26T02:30");
        let status = JobStatus { running: true, ..ran("2026-12-26T02:00", 0) };
        assert_eq!(next_run(&job("daily 02:00"), &status, &now).unwrap(), Some(now));
    }

    #[test]
    fn nothing_runs_that_cannot_be_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let files = ClientFiles::new(dir.path().join("config.json"));
        let config = ClientConfig { jobs: vec![job("hourly")], ..ClientConfig::default() };
        config.save_to(&files.config).unwrap();
        // A directory in its place, as good a reason as a full disk.
        std::fs::create_dir(files.state()).unwrap();
        let error = run_job(&files, "docs", &mut |_| {}).unwrap_err().to_string();
        assert!(error.contains("write"), "and not that there is no server: {error}");
    }

    #[test]
    fn a_job_that_never_ran_is_not_kept_waiting_by_one_that_is_always_late() {
        let dir = tempfile::tempdir().unwrap();
        let files = ClientFiles::new(dir.path().join("config.json"));
        let late = BackupJob { name: "late".into(), ..job("every 1m") };
        let new = BackupJob { name: "new".into(), ..job("daily 02:00") };
        let mut state = State::default();
        let status = JobStatus { path: late.path.clone(), ..ran("2026-12-01T00:00", 0) };
        state.jobs.insert(late.name.clone(), status);
        state.save(&files).unwrap();
        // Without a server every run fails, which is recorded all the same.
        let config = ClientConfig { jobs: vec![late, new], ..ClientConfig::default() };
        config.save_to(&files.config).unwrap();
        let mut log = Log::File(files.log());
        assert!(run_due(&files, &mut log).unwrap());
        let written = std::fs::read_to_string(files.log()).unwrap();
        assert!(written.contains("new: ") && !written.contains("late: "), "{written}");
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(files.agent_lock()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        drop(held);
        assert!(!is_running(&files));
    }
}
