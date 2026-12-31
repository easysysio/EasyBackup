//! Walking a directory, chunking it and pushing the result to the server.

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::chunker::{ChunkConfig, Chunker, hash_chunk};
use crate::client::Client;
use crate::error::{Error, IoContext, Result};
use crate::manifest::{
    Entry, EntryKind, PROTOCOL_VERSION, Snapshot, SnapshotSummary, Stats, validate_repo_name,
};
use crate::pattern::PatternSet;
use crate::protocol::{MAX_ASKED_CHUNKS, MAX_CHECKED_CHUNKS, MAX_MANIFEST_BYTES};
use crate::util::{hostname, now_rfc3339, unix_mtime};

/// Upload queue size. Chunks wait here so that presence can be checked in
/// batches instead of one round trip per chunk.
const PENDING_BYTES_LIMIT: usize = 32 * 1024 * 1024;
const PENDING_CHUNKS_LIMIT: usize = 512;

/// The server removes chunks that no snapshot needs after a day, so in a long
/// backup it is reminded of them. It only notes that every six hours itself.
const RENEW_AFTER: Duration = Duration::from_secs(6 * 60 * 60);

/// How often a backup sends chunks again that the server turns out to lack.
const REPAIRS: u32 = 3;

#[derive(Debug, Clone)]
pub struct BackupOptions {
    pub repo: String,
    /// File or directory to back up.
    pub source: PathBuf,
    pub tags: Vec<String>,
    pub excludes: PatternSet,
    /// Store what a symlink points at instead of the link itself.
    pub follow_symlinks: bool,
    pub chunking: ChunkConfig,
    /// Walk and hash everything, but upload nothing and create no snapshot.
    pub dry_run: bool,
}

impl BackupOptions {
    pub fn new(repo: impl Into<String>, source: impl Into<PathBuf>) -> Self {
        Self {
            repo: repo.into(),
            source: source.into(),
            tags: Vec::new(),
            excludes: PatternSet::default(),
            follow_symlinks: false,
            chunking: ChunkConfig::default(),
            dry_run: false,
        }
    }
}

/// Reported as the backup runs so a CLI or GUI can show what is happening.
#[derive(Debug, Clone)]
pub enum Progress {
    Scanning,
    Scanned { entries: usize, bytes: u64 },
    File { path: String, index: usize, total: usize },
    Uploaded { bytes: u64 },
    Storing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupOutcome {
    pub summary: SnapshotSummary,
    /// Files that could not be read. The rest of the backup still completed.
    pub warnings: Vec<String>,
}

/// Backs up `options.source` into `options.repo`.
pub fn backup(
    client: &Client,
    options: &BackupOptions,
    progress: &mut dyn FnMut(Progress),
) -> Result<BackupOutcome> {
    validate_repo_name(&options.repo)?;

    let (root, single_file) = resolve_source(&options.source)?;
    let mut warnings = Vec::new();

    progress(Progress::Scanning);
    let scanned = match &single_file {
        Some(name) => vec![ScannedEntry {
            portable: name.clone(),
            absolute: root.join(name),
            kind: EntryKind::File,
        }],
        None => scan(&root, &options.excludes, options.follow_symlinks, &mut warnings)?,
    };
    // A disk that is not plugged in leaves an empty directory behind, and a
    // backup of that would in time replace the good ones.
    if scanned.is_empty() {
        let reason = match warnings.first() {
            Some(warning) => format!("nothing in it could be read ({warning})"),
            None if options.excludes.is_empty() => {
                "it is empty. If it is on another disk, is that connected?".into()
            }
            None => "it is empty, or everything in it is excluded".into(),
        };
        return Err(Error::other(format!("nothing to back up in {}: {reason}", root.display())));
    }
    let follow = options.follow_symlinks;
    let scanned_bytes: u64 = scanned
        .iter()
        .filter(|e| e.kind == EntryKind::File)
        .filter_map(|e| metadata_of(&e.absolute, follow).ok().map(|m| m.len()))
        .sum();
    progress(Progress::Scanned { entries: scanned.len(), bytes: scanned_bytes });
    check_manifest_size(&scanned, scanned_bytes)?;

    let client = &client.patient();
    let mut uploader = Uploader::new(client, &options.repo, options.dry_run);
    let mut entries = Vec::with_capacity(scanned.len());
    let total = scanned.len();

    for (index, item) in scanned.into_iter().enumerate() {
        progress(Progress::File { path: item.portable.clone(), index, total });
        match read_entry(&item, options, &mut uploader, progress)? {
            Ok(entry) => entries.push(entry),
            // The rest of a directory is still worth having. Without the only
            // file there is no backup, and calling it one would hide that.
            Err(error) if single_file.is_some() => {
                return Err(error).path_context("read", &item.absolute);
            }
            Err(error) => {
                warnings.push(format!("skipped {}: {error}", item.absolute.display()));
            }
        }
    }
    flush(&mut uploader, progress)?;

    let mut snapshot = Snapshot {
        id: String::new(), // assigned by the server
        repo: options.repo.clone(),
        hostname: hostname(),
        root: root.to_string_lossy().into_owned(),
        file: single_file.clone(),
        created_at: now_rfc3339(),
        tags: options.tags.clone(),
        stats: Stats::default(),
        entries,
        protocol: PROTOCOL_VERSION,
    };

    if options.dry_run {
        snapshot.stats = stats_of(&snapshot, &uploader, &warnings);
        let mut summary = snapshot.summary();
        summary.id = "dry-run".into();
        return Ok(BackupOutcome { summary, warnings });
    }

    let mut attempt = 0;
    loop {
        snapshot.stats = stats_of(&snapshot, &uploader, &warnings);
        progress(Progress::Storing);
        match client.create_snapshot(&snapshot) {
            Ok(summary) => return Ok(BackupOutcome { summary, warnings }),
            // Chunks sent earlier are gone: they turned out to be damaged, say,
            // or this took so long that a cleanup removed them.
            Err(Error::Server { status: 409, .. }) if attempt < REPAIRS => {
                attempt += 1;
                send_again(&mut snapshot, &root, options, &mut uploader, &mut warnings, progress)?;
                if single_file.is_some() && snapshot.entries.is_empty() {
                    return Err(Error::other(warnings.pop().unwrap_or_default()));
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Finds out which chunks of a snapshot the server lacks after all, and reads
/// the files they are from again.
fn send_again(
    snapshot: &mut Snapshot,
    root: &Path,
    options: &BackupOptions,
    uploader: &mut Uploader,
    warnings: &mut Vec<String>,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    uploader.renew()?;
    let total = snapshot.entries.len();
    let mut entries = Vec::with_capacity(total);
    for (index, entry) in std::mem::take(&mut snapshot.entries).into_iter().enumerate() {
        if entry.chunks.iter().all(|hash| uploader.known_present.contains(hash)) {
            entries.push(entry);
            continue;
        }
        progress(Progress::File { path: entry.path.clone(), index, total });
        let absolute = root.join(entry.path.split('/').collect::<PathBuf>());
        let item = ScannedEntry { portable: entry.path, absolute, kind: entry.kind };
        match read_entry(&item, options, uploader, progress)? {
            Ok(entry) => entries.push(entry),
            Err(error) => {
                warnings.push(format!("skipped {}: {error}", item.absolute.display()));
            }
        }
    }
    snapshot.entries = entries;
    flush(uploader, progress)
}

fn flush(uploader: &mut Uploader, progress: &mut dyn FnMut(Progress)) -> Result<()> {
    let before = uploader.uploaded_bytes;
    uploader.flush()?;
    if uploader.uploaded_bytes > before {
        progress(Progress::Uploaded { bytes: uploader.uploaded_bytes - before });
    }
    Ok(())
}

fn stats_of(snapshot: &Snapshot, uploader: &Uploader, warnings: &[String]) -> Stats {
    let mut stats = Stats {
        unique_chunks: snapshot.chunk_hashes().collect::<HashSet<_>>().len() as u64,
        uploaded_bytes: uploader.uploaded_bytes,
        skipped: warnings.len() as u64,
        ..Stats::default()
    };
    for entry in &snapshot.entries {
        match entry.kind {
            EntryKind::Dir => stats.dirs += 1,
            EntryKind::Symlink => stats.symlinks += 1,
            EntryKind::File => stats.files += 1,
        }
        stats.total_bytes += entry.size;
        stats.chunks += entry.chunks.len() as u64;
    }
    stats
}

/// Says so at once when the list of files will be too long for the server,
/// rather than after everything has been uploaded.
fn check_manifest_size(scanned: &[ScannedEntry], bytes: u64) -> Result<()> {
    // What each takes at the very least: the names of the fields, and a hash.
    let entries: usize = scanned.iter().map(|entry| entry.portable.len() + 70).sum();
    let hashes = bytes / ChunkConfig::default().max as u64 * 67;
    if entries as u64 + hashes > MAX_MANIFEST_BYTES as u64 {
        return Err(Error::other(format!(
            "{} files and directories are too many for one backup; back up parts of this \
             directory separately",
            scanned.len()
        )));
    }
    Ok(())
}

fn metadata_of(path: &Path, follow_symlinks: bool) -> std::io::Result<std::fs::Metadata> {
    if follow_symlinks { std::fs::metadata(path) } else { std::fs::symlink_metadata(path) }
}

/// Reads one entry and offers its chunks for uploading.
///
/// The outer error ends the backup; the inner one only concerns this entry.
fn read_entry(
    item: &ScannedEntry,
    options: &BackupOptions,
    uploader: &mut Uploader,
    progress: &mut dyn FnMut(Progress),
) -> Result<std::io::Result<Entry>> {
    let mut entry = Entry {
        path: item.portable.clone(),
        kind: item.kind,
        size: 0,
        mode: None,
        mtime: None,
        chunks: Vec::new(),
        target: None,
    };
    if item.kind != EntryKind::File {
        return Ok(describe(item, options.follow_symlinks, entry));
    }

    let opened = open_file(&item.absolute, options.follow_symlinks)
        .and_then(|file| Ok((file.metadata()?, file)));
    let (metadata, file) = match opened {
        Ok(opened) => opened,
        Err(error) => return Ok(Err(error)),
    };
    entry.mode = file_mode(&metadata);
    entry.mtime = unix_mtime(&metadata);

    let mut chunker = Chunker::new(BufReader::new(file), options.chunking);
    loop {
        match chunker.next_chunk() {
            Ok(None) => return Ok(Ok(entry)),
            Ok(Some(chunk)) => {
                let hash = hash_chunk(&chunk);
                entry.size += chunk.len() as u64;
                let before = uploader.uploaded_bytes;
                uploader.offer(hash.clone(), chunk)?;
                if uploader.uploaded_bytes > before {
                    progress(Progress::Uploaded { bytes: uploader.uploaded_bytes - before });
                }
                entry.chunks.push(hash);
            }
            // Half a file is worse than none: restoring a truncated copy over a
            // good one loses data.
            Err(Error::Io { source, .. }) => return Ok(Err(source)),
            Err(error) => return Ok(Err(std::io::Error::other(error.to_string()))),
        }
    }
}

/// Fills in what there is to know about a directory or a link.
fn describe(item: &ScannedEntry, follow: bool, mut entry: Entry) -> std::io::Result<Entry> {
    let metadata = metadata_of(&item.absolute, follow)?;
    entry.mtime = unix_mtime(&metadata);
    if item.kind == EntryKind::Symlink {
        let target = std::fs::read_link(&item.absolute)?;
        let target = target
            .to_str()
            .ok_or_else(|| std::io::Error::other("what it points at is not valid UTF-8"))?;
        entry.target = Some(target.to_string());
        entry.mode = file_mode(&metadata);
    } else if cfg!(unix) {
        // On Windows a read-only folder is one with a custom icon or the like.
        entry.mode = file_mode(&metadata);
    }
    Ok(entry)
}

/// Opens a regular file, and nothing that took its place since the scan:
/// waiting for a pipe would hold up every backup of this machine.
fn open_file(path: &Path, follow_symlinks: bool) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let no_follow = if follow_symlinks { 0 } else { libc::O_NOFOLLOW };
        options.custom_flags(libc::O_NONBLOCK | no_follow);
    }
    #[cfg(not(unix))]
    let _ = follow_symlinks;
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file any more"));
    }
    Ok(file)
}

/// Has the server read every chunk a snapshot needs, and returns the hashes of
/// those that are missing or damaged.
pub fn verify(client: &Client, snapshot: &Snapshot) -> Result<Vec<String>> {
    let mut hashes: Vec<String> = snapshot.chunk_hashes().map(str::to_string).collect();
    hashes.sort_unstable();
    hashes.dedup();

    let client = client.patient();
    let mut bad = Vec::new();
    for batch in hashes.chunks(MAX_CHECKED_CHUNKS) {
        bad.extend(client.check_chunks(&snapshot.repo, batch)?);
    }
    Ok(bad)
}

/// Backing up a single file is really "back up its parent, with one entry".
fn resolve_source(source: &Path) -> Result<(PathBuf, Option<String>)> {
    let metadata = std::fs::metadata(source).path_context("read the source path", source)?;

    if metadata.is_dir() {
        let root = source.canonicalize().path_context("resolve the source path", source)?;
        return Ok((root, None));
    }
    if metadata.is_file() {
        let absolute = source.canonicalize().path_context("resolve the source path", source)?;
        let parent = absolute
            .parent()
            .ok_or_else(|| Error::other(format!("{} has no parent directory", absolute.display())))?
            .to_path_buf();
        let name = absolute
            .file_name()
            .ok_or_else(|| Error::other(format!("{} has no file name", absolute.display())))?
            .to_str()
            .ok_or_else(|| Error::other(format!("{} is not valid UTF-8", absolute.display())))?
            .to_string();
        return Ok((parent, Some(name)));
    }
    Err(Error::other(format!("{} is neither a file nor a directory", source.display())))
}

struct ScannedEntry {
    portable: String,
    absolute: PathBuf,
    kind: EntryKind,
}

/// What to do about a folder that macOS keeps even from root, such as Downloads.
/// Ordinary permissions fail with another number, `EACCES`.
fn privacy_hint(error: &std::io::Error) -> Option<&'static str> {
    const EPERM: i32 = 1;
    (cfg!(target_os = "macos") && error.raw_os_error() == Some(EPERM)).then_some(
        "macOS protects it. Allow EasyBackup under System Settings > Privacy & Security > Full \
         Disk Access, then restart the Mac. For a command in a terminal, allow the terminal too",
    )
}

/// Depth-first walk in sorted order, so two runs over the same tree produce
/// manifests that diff cleanly.
fn scan(
    root: &Path,
    excludes: &PatternSet,
    follow_symlinks: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<ScannedEntry>> {
    let mut out = Vec::new();
    let pseudo = pseudo_file_systems();
    // Each with the real directories that the links on the way to it are in.
    let mut queue = vec![(root.to_path_buf(), String::new(), Vec::<PathBuf>::new())];

    while let Some((dir, prefix, links)) = queue.pop() {
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(read_dir) => read_dir,
            // An unreadable subdirectory is worth a warning. An unreadable root
            // would store an empty snapshot and call it a backup.
            Err(error) if dir == root => {
                let context = format!("could not read the directory {}", dir.display());
                return Err(match privacy_hint(&error) {
                    Some(hint) => Error::other(format!("{context}: {hint}")),
                    None => Error::io(context, error),
                });
            }
            Err(error) => {
                let reason = privacy_hint(&error).map_or(error.to_string(), str::to_string);
                warnings.push(format!("skipped {}: {reason}", dir.display()));
                continue;
            }
        };

        let mut children: Vec<PathBuf> = Vec::new();
        for entry in read_dir {
            match entry {
                Ok(entry) => children.push(entry.path()),
                Err(error) => {
                    warnings.push(format!("skipped an entry in {}: {error}", dir.display()))
                }
            }
        }
        children.sort();

        for child in children {
            let name = match child.file_name().and_then(|n| n.to_str()) {
                Some(name) => name.to_string(),
                None => {
                    warnings.push(format!("skipped {}: name is not valid UTF-8", child.display()));
                    continue;
                }
            };
            let portable =
                if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if excludes.matches(&portable) {
                continue;
            }

            let metadata = match std::fs::symlink_metadata(&child) {
                Ok(metadata) => metadata,
                Err(error) => {
                    warnings.push(format!("skipped {}: {error}", child.display()));
                    continue;
                }
            };

            let mut links = links.clone();
            let kind = if metadata.file_type().is_symlink() && !follow_symlinks {
                EntryKind::Symlink
            } else if follow_symlinks && metadata.file_type().is_symlink() {
                match std::fs::metadata(&child) {
                    Ok(target) if target.is_dir() => {
                        let (Ok(target), Ok(here)) = (child.canonicalize(), dir.canonicalize())
                        else {
                            warnings.push(format!("skipped {}: it went away", child.display()));
                            continue;
                        };
                        links.push(here);
                        if links.iter().any(|link| link.starts_with(&target)) {
                            warnings.push(format!(
                                "skipped {}: it leads back to a directory it is in",
                                child.display()
                            ));
                            continue;
                        }
                        EntryKind::Dir
                    }
                    Ok(target) if target.is_file() => EntryKind::File,
                    Ok(_) => continue,
                    Err(error) => {
                        warnings.push(format!("skipped {}: {error}", child.display()));
                        continue;
                    }
                }
            } else if metadata.is_dir() {
                EntryKind::Dir
            } else if metadata.is_file() {
                EntryKind::File
            } else {
                // Sockets, fifos and device nodes have no portable meaning in a
                // restore, so leave them out rather than storing something wrong.
                continue;
            };

            if kind == EntryKind::Dir && !pseudo.contains(&child) {
                queue.push((child.clone(), portable.clone(), links));
            }
            out.push(ScannedEntry { portable, absolute: child, kind });
        }
    }

    out.sort_by(|a, b| a.portable.cmp(&b.portable));
    Ok(out)
}

/// Where the kernel shows its own state as files. Those have no contents to back
/// up, and some of them never end or make whoever reads them wait.
fn pseudo_file_systems() -> HashSet<PathBuf> {
    if !cfg!(target_os = "linux") {
        return HashSet::new();
    }
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|mounts| parse_pseudo_file_systems(&mounts))
        .unwrap_or_default()
}

fn parse_pseudo_file_systems(mountinfo: &str) -> HashSet<PathBuf> {
    const PSEUDO: [&str; 20] = [
        "autofs",
        "binfmt_misc",
        "bpf",
        "cgroup",
        "cgroup2",
        "configfs",
        "debugfs",
        "devpts",
        "devtmpfs",
        "efivarfs",
        "fusectl",
        "hugetlbfs",
        "mqueue",
        "nsfs",
        "proc",
        "pstore",
        "rpc_pipefs",
        "securityfs",
        "sysfs",
        "tracefs",
    ];
    mountinfo
        .lines()
        .filter_map(|line| {
            // "36 35 98:0 /root /mount/point options [more...] - type source options"
            let (mount, file_system) = line.split_once(" - ")?;
            let kind = file_system.split(' ').next()?;
            PSEUDO.contains(&kind).then_some(())?;
            let point = mount.split(' ').nth(4)?;
            // The kernel writes these four as octal numbers.
            let point = point
                .replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\");
            Some(PathBuf::from(point))
        })
        .collect()
}

#[cfg(unix)]
fn file_mode(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn file_mode(metadata: &std::fs::Metadata) -> Option<u32> {
    // Windows has no mode bits; record read-only so a restore
    // elsewhere can honour it.
    metadata.permissions().readonly().then_some(0o444)
}

/// Queues chunks, asks the server which it lacks, and uploads only those.
struct Uploader<'a> {
    client: &'a Client,
    repo: &'a str,
    dry_run: bool,
    known_present: HashSet<String>,
    pending: Vec<(String, Vec<u8>)>,
    pending_bytes: usize,
    uploaded_bytes: u64,
    renewed: SystemTime,
}

impl<'a> Uploader<'a> {
    fn new(client: &'a Client, repo: &'a str, dry_run: bool) -> Self {
        Self {
            client,
            repo,
            dry_run,
            known_present: HashSet::new(),
            pending: Vec::new(),
            pending_bytes: 0,
            uploaded_bytes: 0,
            renewed: SystemTime::now(),
        }
    }

    fn offer(&mut self, hash: String, data: Vec<u8>) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        if self.renewed.elapsed().is_ok_and(|elapsed| elapsed > RENEW_AFTER) {
            self.renew()?;
        }
        if self.known_present.contains(&hash) {
            return Ok(());
        }
        self.pending_bytes += data.len();
        self.pending.push((hash, data));
        if self.pending.len() >= PENDING_CHUNKS_LIMIT || self.pending_bytes >= PENDING_BYTES_LIMIT {
            self.flush()?;
        }
        Ok(())
    }

    /// Asks about all chunks again, which also keeps the server from removing
    /// them, and forgets the ones it no longer has.
    fn renew(&mut self) -> Result<()> {
        let known: Vec<String> = self.known_present.iter().cloned().collect();
        for batch in known.chunks(MAX_ASKED_CHUNKS) {
            for missing in self.client.missing_chunks(self.repo, batch)? {
                self.known_present.remove(&missing);
            }
        }
        self.renewed = SystemTime::now();
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;

        let mut hashes: Vec<String> = pending.iter().map(|(hash, _)| hash.clone()).collect();
        hashes.sort_unstable();
        hashes.dedup();

        let missing: HashSet<String> =
            self.client.missing_chunks(self.repo, &hashes)?.into_iter().collect();

        let mut sent = HashSet::new();
        for (hash, data) in pending {
            if missing.contains(&hash) && sent.insert(hash.clone()) {
                self.client.put_chunk(&hash, &data)?;
                self.uploaded_bytes += data.len() as u64;
            }
            self.known_present.insert(hash);
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn folders_that_macos_protects_come_with_advice() {
        let advice = |number| privacy_hint(&std::io::Error::from_raw_os_error(number));
        assert_eq!(advice(1).is_some(), cfg!(target_os = "macos"));
        assert!(advice(13).is_none(), "an ordinary permission");
    }

    #[test]
    fn an_unreadable_source_is_an_error_not_an_empty_backup() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("private");
        std::fs::create_dir(&source).unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads everything regardless, so there is nothing to test there.
        if std::fs::read_dir(&source).is_ok() {
            return;
        }
        let mut warnings = Vec::new();
        assert!(scan(&source, &PatternSet::default(), false, &mut warnings).is_err());
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn links_that_lead_back_are_followed_no_further() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("a/deep")).unwrap();
        std::fs::create_dir(root.join("b")).unwrap();
        symlink("..", root.join("a/deep/up")).unwrap();
        symlink("../b", root.join("a/other")).unwrap();
        symlink("../a", root.join("b/back")).unwrap();
        // Not a loop: the same directory twice is what following links means.
        symlink("a/deep", root.join("shortcut")).unwrap();

        let mut warnings = Vec::new();
        let found = scan(&root, &PatternSet::default(), true, &mut warnings).unwrap();
        assert!(found.iter().any(|entry| entry.portable == "shortcut"));
        assert!(found.len() < 30, "{} entries", found.len());
        assert!(warnings.iter().all(|w| w.contains("leads back")), "{warnings:?}");
        assert!(!warnings.is_empty());
    }

    #[test]
    fn what_took_the_place_of_a_file_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert!(open_file(&pipe, false).is_err(), "and without waiting for a writer");

        std::fs::write(dir.path().join("file"), b"x").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("file", &link).unwrap();
        assert!(open_file(&link, false).is_err());
        assert!(open_file(&link, true).is_ok());
    }

    #[test]
    fn file_systems_of_the_kernel_are_recognised() {
        let mounts = "22 1 0:20 / /proc rw,nosuid shared:5 - proc proc rw\n\
                      23 1 0:21 / /sys rw - sysfs sysfs rw\n\
                      24 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
                      25 1 0:22 / /srv/my\\040jail/proc rw - proc proc rw\n\
                      26 1 0:23 / /home rw - nfs4 server:/proc rw\n";
        let found = parse_pseudo_file_systems(mounts);
        let expected = ["/proc", "/sys", "/srv/my jail/proc"].map(PathBuf::from);
        assert_eq!(found, HashSet::from(expected));
    }
}
