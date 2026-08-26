//! `easybackup` — the command line client.

mod format;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use easybackup_core::backup::{self, BackupOptions, Progress};
use easybackup_core::chunker::ChunkConfig;
use easybackup_core::config::ClientConfig;
use easybackup_core::manifest::EntryKind;
use easybackup_core::pattern::PatternSet;
use easybackup_core::restore::{self, RestoreOptions, RestoreProgress};
use easybackup_core::util::{format_bytes, format_local_time, format_unix_time};
use easybackup_core::{Client, Snapshot};

use crate::format::{StatusLine, dedup_ratio, percent, shorten, table};

#[derive(Debug, Parser)]
#[command(
    name = "easybackup",
    version,
    about = "Back up files to an EasyBackup server and restore them again",
    long_about = "Backs up files to a central EasyBackup server and restores them anywhere.\n\
                  Settings are read from the config file (see `easybackup config path`); the \
                  flags below and the EASYBACKUP_SERVER, EASYBACKUP_TOKEN and EASYBACKUP_REPO \
                  environment variables override it."
)]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,

    #[command(subcommand)]
    command: Command,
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

    /// Suppress progress output
    #[arg(long, short, global = true)]
    quiet: bool,

    /// Answer yes to confirmation prompts
    #[arg(long, short = 'y', global = true)]
    yes: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inspect or change the stored settings
    Config {
        #[command(subcommand)]
        action: ConfigAction,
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
    /// Check that every chunk a snapshot needs is still on the server
    Verify(SnapshotRef),
    /// Delete a snapshot (its data is freed by the next `gc`)
    Forget(SnapshotRef),
    /// Ask the server to delete chunks no snapshot references
    Gc,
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
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("easybackup: {error}");
            for cause in error.chain().skip(1) {
                eprintln!("  caused by: {cause}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<()> {
    match &cli.command {
        Command::Config { action } => config_command(action),
        Command::Status => status(cli),
        Command::Repos => repos(cli),
        Command::Backup(args) => run_backup(cli, args),
        Command::Snapshots(args) => snapshots(cli, args),
        Command::Ls(args) => list_snapshot(cli, args),
        Command::Restore(args) => run_restore(cli, args),
        Command::Verify(args) => verify(cli, &args.snapshot),
        Command::Forget(args) => forget(cli, &args.snapshot),
        Command::Gc => gc(cli),
    }
}

// ---- settings -------------------------------------------------------------

/// The stored config with command line flags layered on top.
fn settings(cli: &Cli) -> Result<ClientConfig> {
    let mut config = ClientConfig::load()?;
    if let Some(server) = &cli.global.server {
        config.server = Some(server.clone());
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

fn config_command(action: &ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Path => {
            println!("{}", ClientConfig::path()?.display());
        }
        ConfigAction::Show => {
            let config = ClientConfig::load()?;
            println!("config file  {}", ClientConfig::path()?.display());
            println!("server       {}", config.server.as_deref().unwrap_or("(not set)"));
            println!(
                "token        {}",
                // The token is a credential; confirm it exists without printing it.
                if config.token.is_some() { "(set)" } else { "(not set)" }
            );
            println!("repository   {}", config.repo.as_deref().unwrap_or("(not set)"));
            println!(
                "excludes     {}",
                if config.excludes.is_empty() {
                    "(none)".to_string()
                } else {
                    config.excludes.join(", ")
                }
            );
        }
        ConfigAction::Set { server, token, repo, excludes } => {
            let mut config = match ClientConfig::path()?.exists() {
                true => ClientConfig::load_from(&ClientConfig::path()?)?,
                false => ClientConfig::default(),
            };
            if let Some(server) = server {
                config.server = Some(server.clone());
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
            config.save()?;
            println!("saved {}", ClientConfig::path()?.display());
        }
    }
    Ok(())
}

// ---- read-only commands ---------------------------------------------------

fn status(cli: &Cli) -> Result<()> {
    let (client, _) = connect(cli)?;
    let info = client.info()?;
    println!("server       {}", client.base_url());
    println!("version      {} (protocol {})", info.version, info.protocol);
    println!("auth         {}", if info.auth_required { "token required" } else { "open" });

    match client.stats() {
        Ok(stats) => {
            println!("repositories {}", stats.repos);
            println!("snapshots    {}", stats.snapshots);
            println!(
                "stored       {} in {} chunks",
                format_bytes(stats.object_bytes),
                stats.objects
            );
        }
        Err(error) if !info.auth_required => return Err(error.into()),
        Err(error) => println!("totals       unavailable ({error})"),
    }
    Ok(())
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
                    s.root.clone()
                } else {
                    format!("{} [{}]", s.root, s.tags.join(","))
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
        .filter(|entry| include.is_empty() || include.matches(&entry.path))
        .collect();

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
        println!("{}: all {} chunks present", snapshot.id, snapshot.stats.unique_chunks);
        return Ok(());
    }
    for hash in missing.iter().take(20) {
        eprintln!("missing chunk {hash}");
    }
    bail!(
        "{} is not restorable: {} chunk(s) are missing from the server",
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
    let mut uploaded = 0u64;
    let outcome = backup::backup(&client, &options, &mut |progress| match progress {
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
    })?;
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
