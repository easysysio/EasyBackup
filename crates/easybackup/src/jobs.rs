//! `easybackup job` and `easybackup agent`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use easybackup_core::agent::{self, ClientFiles, Log, State};
use easybackup_core::config::{BackupJob, ClientConfig};
use easybackup_core::schedule::Schedule;
use easybackup_core::service::{Scope, Service};
use easybackup_core::util::{format_bytes, format_local_time};
use jiff::Zoned;

use crate::format::{StatusLine, table};
use crate::{Cli, backup_progress, config_path};

#[derive(Debug, Subcommand)]
pub enum JobAction {
    /// Choose a directory to back up, on a schedule or by hand
    Add(JobAddArgs),
    /// List the jobs, when they last ran and when they run next
    List,
    /// Change an existing job
    Set(JobSetArgs),
    /// Delete a job; the snapshots it made are kept
    Remove { name: String },
    /// Start a backup now, whatever its schedule says
    Run {
        /// Which job [default: all that are not paused]
        name: Option<String>,
    },
    /// Keep a job but stop running it
    Pause { name: String },
    /// Start running a paused job again
    Resume { name: String },
}

#[derive(Debug, Args)]
pub struct JobAddArgs {
    /// Short name for the job; its snapshots are tagged with it
    name: String,

    /// File or directory to back up
    path: PathBuf,

    /// `every 6h`, `daily 02:00`, `weekdays 18:00`, `weekly mon,thu 02:00`, or
    /// `manual` to only run it by hand
    #[arg(long, short, default_value = "daily 02:00")]
    schedule: Schedule,

    /// Glob of paths to leave out; repeatable
    #[arg(long = "exclude")]
    excludes: Vec<String>,

    /// Extra label for the job's snapshots; repeatable
    #[arg(long = "tag")]
    tags: Vec<String>,
}

#[derive(Debug, Args)]
pub struct JobSetArgs {
    name: String,

    /// Back up this file or directory instead
    #[arg(long)]
    path: Option<PathBuf>,

    /// New schedule
    #[arg(long, short)]
    schedule: Option<Schedule>,

    /// Replace the job's exclude patterns; repeatable
    #[arg(long = "exclude")]
    excludes: Option<Vec<String>>,

    /// Replace the job's extra labels; repeatable
    #[arg(long = "tag")]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Subcommand)]
pub enum AgentAction {
    /// Start the agent now and whenever this machine starts
    Install,
    /// Stop the agent and remove the service
    Uninstall,
    /// Show whether the agent is installed and running
    Status,
    /// Run scheduled jobs in this terminal until interrupted
    Run {
        /// Log to a file instead of the terminal, and detach from the console
        #[arg(long, hide = true)]
        background: bool,
    },
}

pub fn job_command(cli: &Cli, action: &JobAction) -> Result<()> {
    let files = ClientFiles::new(config_path(cli)?);
    if matches!(action, JobAction::Run { .. }) {
        only_saved_settings(cli)?;
    }
    match action {
        JobAction::Add(args) => {
            let mut config = ClientConfig::stored_at(&files.config)?;
            let mut job = BackupJob::new(&args.name, existing(&args.path)?, args.schedule.clone());
            job.excludes = args.excludes.clone();
            job.tags = args.tags.clone();
            job.repo = cli.global.repo.clone();
            // Better to hear this now than from the log at two in the morning.
            config.resolve_repo(job.repo.as_deref())?;
            config.add_job(job)?;
            config.save_to(&files.config)?;
            println!("{}: {}, {}", args.name, args.path.display(), args.schedule);
            if args.schedule == Schedule::Manual {
                println!("start it with `easybackup job run {}`", args.name);
            } else if agent::is_running(&files) {
                println!("the agent will run its first backup within a few seconds");
            } else {
                println!("the agent is not running; start it with `easybackup agent install`");
            }
            Ok(())
        }
        JobAction::List => list(&files),
        JobAction::Set(args) => {
            let path = args.path.as_ref().map(existing).transpose()?;
            edit(&files, &args.name, |job| {
                if let Some(path) = path {
                    job.path = path;
                }
                if let Some(schedule) = &args.schedule {
                    job.schedule = schedule.clone();
                }
                if let Some(excludes) = &args.excludes {
                    job.excludes = excludes.clone();
                }
                if let Some(tags) = &args.tags {
                    job.tags = tags.clone();
                }
                if let Some(repo) = &cli.global.repo {
                    job.repo = Some(repo.clone());
                }
            })?;
            println!("changed {}", args.name);
            Ok(())
        }
        JobAction::Remove { name } => {
            let mut config = ClientConfig::stored_at(&files.config)?;
            config.remove_job(name)?;
            config.save_to(&files.config)?;
            println!("removed {name}; its snapshots are still on the server");
            Ok(())
        }
        JobAction::Run { name: Some(name) } => run(cli, &files, name),
        JobAction::Run { name: None } => run_all(cli, &files),
        JobAction::Pause { name } => {
            edit(&files, name, |job| job.paused = true)?;
            println!("paused {name}");
            Ok(())
        }
        JobAction::Resume { name } => {
            edit(&files, name, |job| job.paused = false)?;
            println!("resumed {name}");
            Ok(())
        }
    }
}

/// Scheduled backups go by the config file alone. Saying otherwise and being
/// ignored could send a backup to the wrong place.
fn only_saved_settings(cli: &Cli) -> Result<()> {
    let global = &cli.global;
    if global.server.is_some() || global.token.is_some() || global.repo.is_some() {
        bail!(
            "jobs and the agent use the saved settings, not --server, --token or --repo; change \
             those with `easybackup config set` or `easybackup job set`"
        );
    }
    Ok(())
}

/// The agent runs in another directory, so jobs are stored with absolute paths.
fn existing(path: &PathBuf) -> Result<PathBuf> {
    if !path.exists() {
        bail!("{} does not exist", path.display());
    }
    std::path::absolute(path).with_context(|| format!("could not resolve {}", path.display()))
}

fn edit(files: &ClientFiles, name: &str, change: impl FnOnce(&mut BackupJob)) -> Result<()> {
    let mut config = ClientConfig::stored_at(&files.config)?;
    let job = config.job_mut(name)?;
    change(job);
    job.validate()?;
    config.save_to(&files.config)?;
    Ok(())
}

fn list(files: &ClientFiles) -> Result<()> {
    let config = ClientConfig::load_at(&files.config)?;
    if config.jobs.is_empty() {
        println!("no jobs yet — add one with `easybackup job add <name> <directory>`");
        return Ok(());
    }

    let state = State::load(files);
    let now = Zoned::now();
    let mut problems = Vec::new();
    let mut rows = Vec::new();
    for job in &config.jobs {
        let status = state.status(job);
        let last = match (&status.last_started, &status.last_error) {
            (None, _) => "never".to_string(),
            (Some(at), Some(error)) => {
                problems.push(format!("{}: {error}", job.name));
                format!("{} FAILED", format_local_time(&at.to_string()))
            }
            (Some(at), None) if status.skipped > 0 => {
                problems.push(format!(
                    "{}: {} path(s) could not be read and are not in the last backup; `easybackup \
                     job run {}` names them",
                    job.name, status.skipped, job.name
                ));
                format!("{} ({} skipped)", format_local_time(&at.to_string()), status.skipped)
            }
            (Some(at), None) => format_local_time(&at.to_string()),
        };
        let next = agent::describe_next_run(job, &status, &now)?;
        rows.push(vec![
            job.name.clone(),
            job.schedule.to_string(),
            last,
            next,
            job.path.display().to_string(),
        ]);
    }
    table(&["JOB", "SCHEDULE", "LAST RUN", "NEXT RUN", "PATH"], &rows);
    for problem in problems {
        eprintln!("\n{problem}");
    }
    let scheduled = config.jobs.iter().any(|job| job.schedule != Schedule::Manual);
    if scheduled && !agent::is_running(files) {
        eprintln!(
            "\nthe agent is not running, so nothing runs by itself: `easybackup agent install`"
        );
    }
    Ok(())
}

/// Runs every job that is not paused. One failing does not stop the others.
fn run_all(cli: &Cli, files: &ClientFiles) -> Result<()> {
    let config = ClientConfig::load_at(&files.config)?;
    let jobs: Vec<_> = config.jobs.iter().filter(|job| !job.paused).collect();
    if jobs.is_empty() {
        bail!("there is nothing to run — add a job with `easybackup job add <name> <directory>`");
    }
    let mut failed = 0;
    for job in &jobs {
        println!("{}: {}", job.name, job.path.display());
        if let Err(error) = run(cli, files, &job.name) {
            eprintln!("{} failed: {error}", job.name);
            failed += 1;
        }
    }
    if failed > 0 {
        bail!("{failed} of {} jobs failed", jobs.len());
    }
    Ok(())
}

fn run(cli: &Cli, files: &ClientFiles, name: &str) -> Result<()> {
    let mut status = StatusLine::new(cli.global.quiet);
    let result = agent::run_job(files, name, &mut backup_progress(&mut status));
    status.clear();
    let outcome = result?;

    for warning in &outcome.warnings {
        eprintln!("warning: {warning}");
    }
    let stats = &outcome.summary.stats;
    println!(
        "snapshot {} stored in {} — {} files, {}, {} uploaded",
        outcome.summary.id,
        outcome.summary.repo,
        stats.files,
        format_bytes(stats.total_bytes),
        format_bytes(stats.uploaded_bytes)
    );
    Ok(())
}

pub fn agent_command(cli: &Cli, action: &AgentAction) -> Result<()> {
    let files = ClientFiles::new(config_path(cli)?);
    let scope = Scope::for_config(&files.config);
    only_saved_settings(cli)?;
    match action {
        AgentAction::Install => {
            // Surface a missing server or an untrusted certificate while
            // somebody is looking, rather than in the log.
            let config = ClientConfig::load_at(&files.config)?;
            let client = config.client()?;
            let context = "the agent would not be able to do backups";
            if config.jobs.is_empty() {
                client.whoami().context(context)?;
            }
            for job in &config.jobs {
                let repo = config.resolve_repo(job.repo.as_deref())?;
                client.check_access(&repo).with_context(|| format!("{context} ({})", job.name))?;
            }

            let service = Service::new(&files.config, scope)?;
            service.install()?;
            println!("installed; the agent runs {}", service.program.display());
            println!("config       {}", service.config.display());
            warn_if_replaceable(&service);
            if config.jobs.is_empty() {
                println!("no jobs yet — add one with `easybackup job add <name> <directory>`");
            }
            if cfg!(target_os = "linux") && scope == Scope::User {
                println!("to keep it running while you are logged out: `loginctl enable-linger`");
            }
            if cfg!(target_os = "macos") {
                println!(
                    "macOS only lets it read Documents, Desktop and similar folders once that \
                     program has Full Disk Access in System Settings"
                );
            }
            Ok(())
        }
        AgentAction::Uninstall => {
            Service::uninstall(scope)?;
            println!("removed the agent; jobs and snapshots are untouched");
            Ok(())
        }
        AgentAction::Status => {
            // Without access to the files, everything would look switched off.
            ClientConfig::stored_at(&files.config)?;
            println!("installed    {}", if Service::is_installed(scope) { "yes" } else { "no" });
            println!("running      {}", if agent::is_running(&files) { "yes" } else { "no" });
            println!("config       {}", files.config.display());
            if files.log().exists() {
                println!("log          {}", files.log().display());
            } else if cfg!(target_os = "linux") {
                let user = if scope == Scope::User { "--user " } else { "" };
                println!("log          journalctl {user}-u easybackup-agent");
            }
            Ok(())
        }
        AgentAction::Run { background } => {
            let mut log = if *background { Log::File(files.log()) } else { Log::Stderr };
            if *background {
                detach_console();
            }
            if let Err(error) = agent::run(&files, &mut log) {
                log.line(&format!("agent stopped: {error}"));
                return Err(error.into());
            }
            Ok(())
        }
    }
}

fn warn_if_replaceable(service: &Service) {
    if service.is_replaceable() {
        eprintln!(
            "warning: the agent runs as root, but other users can replace {} or a directory it is \
             in. Better: use the installer, or copy it to a place that only root can change, and \
             install the agent from there",
            service.program.display()
        );
    }
}

/// Closes the console window the Task Scheduler opens for a console program.
#[cfg(windows)]
fn detach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FreeConsole() -> i32;
    }
    // SAFETY: takes no arguments; failing only means there was no console.
    unsafe {
        FreeConsole();
    }
}

#[cfg(not(windows))]
fn detach_console() {}
