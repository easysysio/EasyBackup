//! `easybackup` — the client: commands everywhere and, on Windows and macOS, a
//! window when it is started without one.

mod format;
mod jobs;
mod register;
#[cfg(any(windows, target_os = "macos"))]
mod window;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, CommandFactory, Parser, Subcommand};
use easybackup_core::backup::{self, BackupOptions, Progress};
use easybackup_core::chunker::ChunkConfig;
use easybackup_core::client::Trust;
use easybackup_core::config::ClientConfig;
use easybackup_core::manifest::EntryKind;
use easybackup_core::pattern::PatternSet;
use easybackup_core::protocol::{Identity, IdentityKind};
use easybackup_core::restore::{self, RestoreOptions, RestoreProgress};
use easybackup_core::tls::Fingerprint;
use easybackup_core::util::{format_bytes, format_local_time, format_unix_time};
use easybackup_core::{Client, Snapshot};

use crate::format::{StatusLine, dedup_ratio, percent, shorten, table};

#[cfg(any(windows, target_os = "macos"))]
const AFTER_HELP: &str = "Without a command, this opens the EasyBackup window.";
#[cfg(not(any(windows, target_os = "macos")))]
const AFTER_HELP: &str = "";

#[derive(Debug, Parser)]
#[command(
    name = "easybackup",
    version,
    about = "Back up files to an EasyBackup server and restore them again",
    long_about = "Backs up files to a central EasyBackup server and restores them anywhere.\n\
                  Settings are read from the config file (see `easybackup config path`); the \
                  flags below and the EASYBACKUP_SERVER, EASYBACKUP_TOKEN and EASYBACKUP_REPO \
                  environment variables override it.",
    after_help = AFTER_HELP
)]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Args)]
struct GlobalArgs {
    /// Server address, e.g. https://backup.lan:8787
    #[arg(long, global = true)]
    server: Option<String>,

    /// Access token for the server
    #[arg(long, global = true)]
    token: Option<String>,

    /// Repository to act on
    #[arg(long, global = true)]
    repo: Option<String>,

    /// Use this config file instead of the default one
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Use the machine-wide config file even if there is none yet (needs an administrator)
    #[arg(long, global = true, conflicts_with = "config")]
    system: bool,

    /// Suppress progress output
    #[arg(long, short, global = true)]
    quiet: bool,

    /// Answer yes to confirmation prompts
    #[arg(long, short = 'y', global = true)]
    yes: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Add this machine to a server, with your name and password there
    Register(register::RegisterArgs),
    /// Inspect or change the stored settings
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Check the server's certificate and remember it
    Trust {
        /// Expected fingerprint; skips the question if it matches
        #[arg(long)]
        fingerprint: Option<Fingerprint>,
    },
    /// Manage the directories this machine backs up on a schedule
    Job {
        #[command(subcommand)]
        action: jobs::JobAction,
    },
    /// Run scheduled jobs, or install the service that does
    Agent {
        #[command(subcommand)]
        action: jobs::AgentAction,
    },
    /// Show what the server reports about itself
    Status,
    /// List repositories on the server
    Repos,
    /// Back up a file or directory
    Backup(BackupArgs),
    /// List snapshots
    Snapshots(SnapshotsArgs),
    /// List the contents of a snapshot
    Ls(LsArgs),
    /// Restore a snapshot into a directory
    Restore(RestoreArgs),
    /// Have the server read everything a snapshot needs, to check that it is intact
    Verify(SnapshotRef),
    /// Delete a snapshot (its data is freed by the next `gc`)
    Forget(SnapshotRef),
    /// Ask the server to delete chunks no snapshot references
    Gc,
    /// Serve the window that listens on PORT, with this process's rights
    #[cfg(any(windows, target_os = "macos"))]
    #[command(hide = true)]
    Helper { port: u16, secret: PathBuf },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Print the current settings
    Show,
    /// Print the path of the config file
    Path,
    /// Change settings and save them
    Set {
        /// Server address to store
        #[arg(long)]
        server: Option<String>,
        /// Access token to store
        #[arg(long)]
        token: Option<String>,
        /// Default repository to store
        #[arg(long)]
        repo: Option<String>,
        /// Fingerprint of the one server certificate to accept
        #[arg(long)]
        fingerprint: Option<Fingerprint>,
        /// Permit unencrypted http:// to other machines
        #[arg(long, value_name = "BOOL")]
        allow_http: Option<bool>,
        /// Replace the always-on exclude patterns
        #[arg(long = "exclude")]
        excludes: Option<Vec<String>>,
    },
}

#[derive(Debug, Args)]
struct BackupArgs {
    /// File or directory to back up
    path: PathBuf,

    /// Label to attach to the snapshot; repeatable
    #[arg(long = "tag")]
    tags: Vec<String>,

    /// Glob of paths to leave out; repeatable
    #[arg(long = "exclude")]
    excludes: Vec<String>,

    /// Store what symlinks point at instead of the links
    #[arg(long)]
    follow_symlinks: bool,

    /// Report what would be stored without uploading anything
    #[arg(long)]
    dry_run: bool,

    /// Print the resulting snapshot as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SnapshotsArgs {
    /// List snapshots from every repository
    #[arg(long)]
    all: bool,

    /// Show at most this many, newest first
    #[arg(long)]
    limit: Option<usize>,

    /// Print as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct LsArgs {
    /// Snapshot id, or `latest`
    snapshot: String,

    /// Show sizes, permissions and modification times
    #[arg(long, short)]
    long: bool,

    /// Only list paths matching this glob; repeatable
    #[arg(long = "include")]
    includes: Vec<String>,

    /// Print as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct RestoreArgs {
    /// Snapshot id, or `latest`
    snapshot: String,

    /// Directory to restore into
    #[arg(long, short)]
    target: PathBuf,

    /// Only restore paths matching this glob; repeatable
    #[arg(long = "include")]
    includes: Vec<String>,

    /// Overwrite files that already exist in the target
    #[arg(long)]
    force: bool,

    /// Do not reapply permissions and modification times
    #[arg(long)]
    no_metadata: bool,
}

#[derive(Debug, Args)]
struct SnapshotRef {
    /// Snapshot id, or `latest`
    snapshot: String,
}

fn main() -> ExitCode {
    quit_when_nobody_listens();
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("easybackup: {error}");
            for cause in error.chain().skip(1) {
                eprintln!("  caused by: {cause}");
            }
            if needs_administrator(&cli, &error) {
                eprintln!(
                    "This machine's settings are in {}, so this needs {}.",
                    ClientConfig::system_path().display(),
                    if cfg!(windows) { "an administrator's terminal" } else { "`sudo`" }
                );
            }
            ExitCode::FAILURE
        }
    }
}

/// `easybackup ls latest | head` closes our output early, which is no reason for
/// Rust's report of a crash.
fn quit_when_nobody_listens() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let message = panic.payload().downcast_ref::<String>();
        if message.is_some_and(|message| message.starts_with("failed printing to std")) {
            std::process::exit(1);
        }
        report(panic);
    }));
}

/// Whether a command failed because the machine-wide config file is off limits.
fn needs_administrator(cli: &Cli, error: &anyhow::Error) -> bool {
    let denied = |error: &std::io::Error| error.kind() == std::io::ErrorKind::PermissionDenied;
    if !error.chain().any(|cause| cause.downcast_ref().is_some_and(denied)) {
        return false;
    }
    let system = ClientConfig::system_path();
    match &cli.command {
        Some(Command::Register(_)) => cli.global.config.is_none(),
        _ => {
            config_path(cli).is_ok_and(|path| path == system)
                && std::fs::File::open(&system).is_err_and(|error| denied(&error))
        }
    }
}

fn run(cli: &Cli) -> Result<()> {
    let Some(command) = &cli.command else { return without_command(cli) };
    match command {
        Command::Register(args) => register::register(cli, args),
        Command::Config { action } => config_command(cli, action),
        Command::Trust { fingerprint } => trust(cli, *fingerprint),
        Command::Job { action } => jobs::job_command(cli, action),
        Command::Agent { action } => jobs::agent_command(cli, action),
        Command::Status => status(cli),
        Command::Repos => repos(cli),
        Command::Backup(args) => run_backup(cli, args),
        Command::Snapshots(args) => snapshots(cli, args),
        Command::Ls(args) => list_snapshot(cli, args),
        Command::Restore(args) => run_restore(cli, args),
        Command::Verify(args) => verify(cli, &args.snapshot),
        Command::Forget(args) => forget(cli, &args.snapshot),
        Command::Gc => gc(cli),
        #[cfg(any(windows, target_os = "macos"))]
        Command::Helper { port, secret } => window::help(cli, *port, secret),
    }
}

/// Opens the window, where there is one.
fn without_command(cli: &Cli) -> Result<()> {
    #[cfg(any(windows, target_os = "macos"))]
    if std::env::var_os("SSH_CONNECTION").is_none() {
        return window::open(cli);
    }
    let _ = cli;
    Cli::command().print_help()?;
    std::process::exit(2);
}

// ---- settings -------------------------------------------------------------

fn config_path(cli: &Cli) -> Result<PathBuf> {
    match &cli.global.config {
        Some(path) => Ok(path.clone()),
        None if cli.global.system => Ok(ClientConfig::system_path()),
        None => Ok(ClientConfig::path()?),
    }
}

/// The stored config with command line flags layered on top.
fn settings(cli: &Cli) -> Result<ClientConfig> {
    let mut config = ClientConfig::load_at(&config_path(cli)?)?;
    if let Some(server) = &cli.global.server {
        config.set_server(server);
    }
    if let Some(token) = &cli.global.token {
        config.token = Some(token.clone());
    }
    if let Some(repo) = &cli.global.repo {
        config.repo = Some(repo.clone());
    }
    Ok(config)
}

fn connect(cli: &Cli) -> Result<(Client, ClientConfig)> {
    let config = settings(cli)?;
    let client = config.client()?;
    Ok((client, config))
}

fn config_command(cli: &Cli, action: &ConfigAction) -> Result<()> {
    let path = config_path(cli)?;
    match action {
        ConfigAction::Path => {
            println!("{}", path.display());
        }
        ConfigAction::Show => {
            let config = ClientConfig::load_at(&path)?;
            println!("config file  {}", path.display());
            println!("server       {}", config.server.as_deref().unwrap_or("(not set)"));
            println!(
                "token        {}",
                // The token is a credential; confirm it exists without printing it.
                if config.token.is_some() { "(set)" } else { "(not set)" }
            );
            println!(
                "certificate  {}",
                config.fingerprint.as_deref().unwrap_or("(must be publicly signed)")
            );
            if config.allow_http {
                println!("allow http   yes — unencrypted connections are permitted");
            }
            println!("repository   {}", config.repo.as_deref().unwrap_or("(not set)"));
            println!(
                "excludes     {}",
                if config.excludes.is_empty() {
                    "(none)".to_string()
                } else {
                    config.excludes.join(", ")
                }
            );
            println!("jobs         {}", config.jobs.len());
        }
        ConfigAction::Set { server, token, repo, fingerprint, allow_http, excludes } => {
            let mut config = ClientConfig::stored_at(&path)?;
            if let Some(server) = server {
                config.set_server(server);
            }
            if let Some(fingerprint) = fingerprint {
                config.fingerprint = Some(fingerprint.to_string());
            }
            if let Some(allow_http) = allow_http {
                config.allow_http = *allow_http;
            }
            if let Some(token) = token {
                config.token = Some(token.clone());
            }
            if let Some(repo) = repo {
                easybackup_core::manifest::validate_repo_name(repo)?;
                config.repo = Some(repo.clone());
            }
            if let Some(excludes) = excludes {
                config.excludes = excludes.clone();
            }
            config.save_to(&path)?;
            println!("saved {}", path.display());
        }
    }
    Ok(())
}

/// The fingerprint of the certificate a server presents, if it uses TLS, and
/// whether a public authority vouches for it. `probe` must not pin one.
fn probe_certificate(probe: &Client) -> Result<(Option<Fingerprint>, bool)> {
    let publicly_trusted = match probe.info() {
        Ok(_) => true,
        Err(easybackup_core::Error::UntrustedServer { .. }) => false,
        Err(error) => return Err(error.into()),
    };
    Ok((probe.server_fingerprint(), publicly_trusted))
}

/// Shows the certificate the configured server presents and pins it.
fn trust(cli: &Cli, expected: Option<Fingerprint>) -> Result<()> {
    let path = config_path(cli)?;
    // The address may come from a flag or the environment; it is what gets saved.
    let settings = settings(cli)?;
    let server = settings.server.clone().context("no server configured — pass --server <url>")?;

    // No token and no pin: this only looks at what is there.
    let probe = Client::with_trust(&server, None, Trust::default())?;
    let (presented, publicly_trusted) = probe_certificate(&probe)?;
    let Some(presented) = presented else {
        bail!("{} does not use TLS, so it has no certificate to trust", probe.base_url());
    };

    println!("server       {}", probe.base_url());
    println!("fingerprint  {presented}");
    match expected {
        Some(expected) if expected != presented => {
            bail!("that is not the expected certificate ({expected}); nothing was changed")
        }
        Some(_) => {}
        None if publicly_trusted => {
            println!("signed by a public authority — it is trusted without pinning it");
            return Ok(());
        }
        None => {
            if let Some(previous) = &settings.fingerprint
                && *previous != presented.to_string()
            {
                println!("previously   {previous}");
            }
            println!("Compare it with `easybackup-server --fingerprint` on the server.");
            // The token and the files go to whoever holds this certificate, so
            // `--yes` is not enough to accept it.
            if !std::io::stdin().is_terminal() {
                bail!("pass --fingerprint to confirm the server's certificate");
            }
            if !confirm("Is it the same?", false)? {
                println!("cancelled — nothing was changed");
                return Ok(());
            }
        }
    }

    let mut config = ClientConfig::stored_at(&path)?;
    config.set_server(&server);
    config.fingerprint = Some(presented.to_string());
    config.save_to(&path)?;
    println!("trusted; saved {}", path.display());
    Ok(())
}

// ---- read-only commands ---------------------------------------------------

fn status(cli: &Cli) -> Result<()> {
    let (client, _) = connect(cli)?;
    let info = client.info()?;
    println!("server       {}", client.base_url());
    println!("version      {} (protocol {})", info.version, info.protocol);
    let identity = client.whoami()?;
    println!("access       {}", describe(&identity));

    // Totals cover every machine's backups, so only administrators get them.
    if identity.admin {
        let stats = client.stats()?;
        println!("repositories {}", stats.repos);
        println!("snapshots    {}", stats.snapshots);
        println!("stored       {} in {} chunks", format_bytes(stats.object_bytes), stats.objects);
    }
    Ok(())
}

fn describe(identity: &Identity) -> String {
    let name = identity.name.as_deref().unwrap_or("?");
    match (identity.kind, &identity.repo) {
        (IdentityKind::Anonymous, _) => "open to everyone".into(),
        (IdentityKind::Token, _) => "full-access token".into(),
        (IdentityKind::User, _) => format!("user {name}"),
        (IdentityKind::Client, Some(repo)) => format!("client {name}, repository {repo}"),
        (IdentityKind::Client, None) => format!("client {name}"),
    }
}

fn repos(cli: &Cli) -> Result<()> {
    let (client, _) = connect(cli)?;
    let repos = client.repos()?;
    if repos.is_empty() {
        println!("no repositories yet — the first backup creates one");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = repos
        .iter()
        .map(|repo| {
            vec![
                repo.name.clone(),
                repo.snapshots.to_string(),
                repo.latest_snapshot
                    .as_deref()
                    .map(format_local_time)
                    .unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    table(&["REPOSITORY", "SNAPSHOTS", "LATEST"], &rows);
    Ok(())
}

fn snapshots(cli: &Cli, args: &SnapshotsArgs) -> Result<()> {
    let (client, config) = connect(cli)?;
    let repo = if args.all { None } else { Some(config.resolve_repo(None)?) };
    let mut snapshots = client.snapshots(repo.as_deref())?;
    if let Some(limit) = args.limit {
        snapshots.truncate(limit);
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&snapshots)?);
        return Ok(());
    }
    if snapshots.is_empty() {
        println!("no snapshots yet");
        return Ok(());
    }

    let rows: Vec<Vec<String>> = snapshots
        .iter()
        .map(|s| {
            vec![
                s.id.clone(),
                s.repo.clone(),
                format_local_time(&s.created_at),
                s.hostname.clone(),
                s.stats.files.to_string(),
                format_bytes(s.stats.total_bytes),
                if s.tags.is_empty() {
                    s.source()
                } else {
                    format!("{} [{}]", s.source(), s.tags.join(","))
                },
            ]
        })
        .collect();
    table(&["ID", "REPOSITORY", "CREATED", "HOST", "FILES", "SIZE", "SOURCE"], &rows);
    Ok(())
}

fn list_snapshot(cli: &Cli, args: &LsArgs) -> Result<()> {
    let (client, config) = connect(cli)?;
    let repo = config.resolve_repo(None)?;
    let snapshot = fetch_snapshot(&client, &repo, &args.snapshot)?;

    let include = PatternSet::new(args.includes.clone());
    let entries: Vec<_> = snapshot
        .entries
        .iter()
        .filter(|entry| include.is_empty() || include.covers(&entry.path))
        .collect();
    if entries.is_empty() && !include.is_empty() && !args.json {
        bail!("nothing in snapshot {} matches", snapshot.id);
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }

    if args.long {
        let rows: Vec<Vec<String>> = entries
            .iter()
            .map(|entry| {
                vec![
                    kind_label(entry.kind).to_string(),
                    entry.mode.map(|m| format!("{m:04o}")).unwrap_or_else(|| "-".into()),
                    format_bytes(entry.size),
                    entry.mtime.map(format_unix_time).unwrap_or_else(|| "-".into()),
                    match &entry.target {
                        Some(target) => format!("{} -> {target}", entry.path),
                        None => entry.path.clone(),
                    },
                ]
            })
            .collect();
        table(&["KIND", "MODE", "SIZE", "MODIFIED", "PATH"], &rows);
    } else {
        for entry in &entries {
            println!("{}", entry.path);
        }
    }

    eprintln!(
        "{} entries, {} in {}",
        entries.len(),
        format_bytes(entries.iter().map(|e| e.size).sum()),
        snapshot.id
    );
    Ok(())
}

fn verify(cli: &Cli, reference: &str) -> Result<()> {
    let (client, config) = connect(cli)?;
    let repo = config.resolve_repo(None)?;
    let snapshot = fetch_snapshot(&client, &repo, reference)?;

    let missing = backup::verify(&client, &snapshot)?;
    if missing.is_empty() {
        println!(
            "{}: all {} chunks are there and intact",
            snapshot.id, snapshot.stats.unique_chunks
        );
        return Ok(());
    }
    for hash in missing.iter().take(20) {
        eprintln!("missing or damaged chunk {hash}");
    }
    bail!(
        "{} cannot be restored completely: {} chunk(s) are missing or damaged on the server. If \
         the files are still unchanged on this machine, back it up again to repair them",
        snapshot.id,
        missing.len()
    );
}

// ---- commands that change something ---------------------------------------

fn run_backup(cli: &Cli, args: &BackupArgs) -> Result<()> {
    let (client, config) = connect(cli)?;
    let repo = config.resolve_repo(None)?;

    let mut excludes = config.excludes.clone();
    excludes.extend(args.excludes.iter().cloned());

    let options = BackupOptions {
        repo: repo.clone(),
        source: args.path.clone(),
        tags: args.tags.clone(),
        excludes: PatternSet::new(excludes),
        follow_symlinks: args.follow_symlinks,
        chunking: ChunkConfig::default(),
        dry_run: args.dry_run,
    };

    let mut status = StatusLine::new(cli.global.quiet || args.json);
    let outcome = backup::backup(&client, &options, &mut backup_progress(&mut status))?;
    status.clear();

    for warning in &outcome.warnings {
        eprintln!("warning: {warning}");
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcome.summary)?);
        return Ok(());
    }

    let stats = &outcome.summary.stats;
    if args.dry_run {
        println!("dry run — nothing was uploaded");
    } else {
        println!("snapshot {} stored in {}", outcome.summary.id, repo);
    }
    println!("  {} files, {} directories, {} symlinks", stats.files, stats.dirs, stats.symlinks);
    println!(
        "  {} of data in {} chunks ({} unique)",
        format_bytes(stats.total_bytes),
        stats.chunks,
        stats.unique_chunks
    );
    if !args.dry_run {
        println!(
            "  uploaded {} — {}",
            format_bytes(stats.uploaded_bytes),
            dedup_ratio(stats.total_bytes, stats.uploaded_bytes)
        );
    }
    if !outcome.warnings.is_empty() {
        println!("  {} path(s) were skipped, see the warnings above", outcome.warnings.len());
    }
    Ok(())
}

/// Shows a backup's progress on the status line.
fn backup_progress(status: &mut StatusLine) -> impl FnMut(Progress) + '_ {
    let mut uploaded = 0u64;
    move |progress| match progress {
        Progress::Scanning => status.set("scanning…"),
        Progress::Scanned { entries, bytes } => {
            status.set(&format!("{entries} entries, {}", format_bytes(bytes)))
        }
        Progress::File { path, index, total } => status.set(&format!(
            "[{}] {} of {total}  {}",
            percent(index, total),
            index + 1,
            shorten(&path, 48)
        )),
        Progress::Uploaded { bytes } => {
            uploaded += bytes;
            status.set(&format!("uploaded {}", format_bytes(uploaded)));
        }
        Progress::Storing => status.set("storing the manifest…"),
    }
}

fn run_restore(cli: &Cli, args: &RestoreArgs) -> Result<()> {
    let (client, config) = connect(cli)?;
    let repo = config.resolve_repo(None)?;
    let snapshot = fetch_snapshot(&client, &repo, &args.snapshot)?;

    if args.force
        && !confirm(
            &format!(
                "Restoring {} into {} will overwrite existing files. Continue?",
                snapshot.id,
                args.target.display()
            ),
            cli.global.yes,
        )?
    {
        println!("cancelled");
        return Ok(());
    }

    let options = RestoreOptions {
        repo: repo.clone(),
        snapshot: snapshot.id.clone(),
        target: args.target.clone(),
        include: PatternSet::new(args.includes.clone()),
        overwrite: args.force,
        restore_metadata: !args.no_metadata,
    };

    let mut status = StatusLine::new(cli.global.quiet);
    let mut written = 0u64;
    let mut planned = 0u64;
    let outcome =
        restore::restore_manifest(&client, &snapshot, &options, &mut |progress| match progress {
            RestoreProgress::Fetching => status.set("fetching the manifest…"),
            RestoreProgress::Planned { entries, bytes } => {
                planned = bytes;
                status.set(&format!("restoring {entries} entries, {}", format_bytes(bytes)));
            }
            RestoreProgress::File { path, index, total } => status.set(&format!(
                "[{}] {} of {total}  {}",
                percent(index, total),
                index + 1,
                shorten(&path, 48)
            )),
            RestoreProgress::Wrote { bytes } => {
                written += bytes;
                if planned > 0 {
                    status.set(&format!(
                        "written {} of {}",
                        format_bytes(written),
                        format_bytes(planned)
                    ));
                }
            }
        })?;
    status.clear();

    for warning in &outcome.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "restored {} files, {} directories and {} symlinks ({}) into {}",
        outcome.files,
        outcome.dirs,
        outcome.symlinks,
        format_bytes(outcome.bytes),
        args.target.display()
    );
    if outcome.skipped > 0 {
        println!(
            "  {} entries already existed and were left alone (use --force to replace them)",
            outcome.skipped
        );
    }
    if outcome.failed > 0 {
        bail!("{} entries could not be restored, see the warnings above", outcome.failed);
    }
    Ok(())
}

fn forget(cli: &Cli, reference: &str) -> Result<()> {
    let (client, config) = connect(cli)?;
    let repo = config.resolve_repo(None)?;
    let snapshot = fetch_snapshot(&client, &repo, reference)?;

    if !confirm(
        &format!(
            "Forget snapshot {} ({}, {} files) from {repo}?",
            snapshot.id,
            format_local_time(&snapshot.created_at),
            snapshot.stats.files
        ),
        cli.global.yes,
    )? {
        println!("cancelled");
        return Ok(());
    }

    client.delete_snapshot(&repo, &snapshot.id)?;
    println!("forgot {}; run `easybackup gc` to reclaim its space", snapshot.id);
    Ok(())
}

fn gc(cli: &Cli) -> Result<()> {
    let (client, _) = connect(cli)?;
    if !confirm(
        "Delete every chunk no snapshot references? This cannot be undone.",
        cli.global.yes,
    )? {
        println!("cancelled");
        return Ok(());
    }
    let report = client.collect_garbage()?;
    println!(
        "removed {} chunks, freed {}; {} chunks are still in use",
        report.removed_objects,
        format_bytes(report.freed_bytes),
        report.kept_objects
    );
    Ok(())
}

// ---- shared helpers -------------------------------------------------------

/// Resolves a snapshot id, or the alias `latest`.
fn fetch_snapshot(client: &Client, repo: &str, reference: &str) -> Result<Snapshot> {
    if reference == "latest" {
        let summaries = client.snapshots(Some(repo))?;
        let latest =
            summaries.first().with_context(|| format!("repository {repo} has no snapshots yet"))?;
        return Ok(client.snapshot(repo, &latest.id)?);
    }
    Ok(client.snapshot(repo, reference)?)
}

fn kind_label(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Dir => "dir",
        EntryKind::File => "file",
        EntryKind::Symlink => "link",
    }
}

/// Asks before doing something irreversible. Non-interactive runs must pass
/// `--yes` rather than being assumed to agree.
fn confirm(question: &str, assume_yes: bool) -> Result<bool> {
    if assume_yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        bail!("{question} (refusing to guess — pass --yes to confirm)");
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush().ok();

    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).context("could not read your answer")?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}
