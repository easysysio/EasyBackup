//! Rebuilding files from a snapshot manifest.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::client::Client;
use crate::error::{Error, IoContext, Result};
use crate::manifest::{Entry, EntryKind, Snapshot, is_representable, resolve_under};
use crate::pattern::PatternSet;

/// Recently fetched chunks are kept around; repeated content inside one
/// snapshot is common and re-downloading it would be wasteful.
const CACHE_BYTES_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RestoreOptions {
    pub repo: String,
    pub snapshot: String,
    /// Directory the snapshot is written into.
    pub target: PathBuf,
    /// When non-empty, only matching paths are restored.
    pub include: PatternSet,
    /// Replace files that already exist in the target.
    pub overwrite: bool,
    /// Reapply permissions and modification times.
    pub restore_metadata: bool,
}

impl RestoreOptions {
    pub fn new(
        repo: impl Into<String>,
        snapshot: impl Into<String>,
        target: impl Into<PathBuf>,
    ) -> Self {
        Self {
            repo: repo.into(),
            snapshot: snapshot.into(),
            target: target.into(),
            include: PatternSet::default(),
            overwrite: false,
            restore_metadata: true,
        }
    }
}

#[derive(Debug, Clone)]
pub enum RestoreProgress {
    Fetching,
    Planned { entries: usize, bytes: u64 },
    File { path: String, index: usize, total: usize },
    Wrote { bytes: u64 },
}

#[derive(Debug, Clone, Default)]
pub struct RestoreOutcome {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub bytes: u64,
    /// Entries left alone because they already existed and `overwrite` was off.
    pub skipped: u64,
    /// Entries that should have been restored and were not; `warnings` says why.
    pub failed: u64,
    pub warnings: Vec<String>,
}

impl RestoreOutcome {
    fn fail(&mut self, entry: &Entry, reason: impl std::fmt::Display) {
        self.failed += 1;
        self.warnings.push(format!("could not restore {}: {reason}", entry.path));
    }
}

/// Fetches a manifest and restores it.
pub fn restore(
    client: &Client,
    options: &RestoreOptions,
    progress: &mut dyn FnMut(RestoreProgress),
) -> Result<RestoreOutcome> {
    progress(RestoreProgress::Fetching);
    let snapshot = client.snapshot(&options.repo, &options.snapshot)?;
    restore_manifest(client, &snapshot, options, progress)
}

/// Restores an already-fetched manifest.
///
/// `Ok` does not mean that everything was restored: see [`RestoreOutcome::failed`].
pub fn restore_manifest(
    client: &Client,
    snapshot: &Snapshot,
    options: &RestoreOptions,
    progress: &mut dyn FnMut(RestoreProgress),
) -> Result<RestoreOutcome> {
    let client = &client.patient();
    let mut selected: Vec<&Entry> = snapshot
        .entries
        .iter()
        .filter(|entry| options.include.is_empty() || options.include.covers(&entry.path))
        .collect();
    if selected.is_empty() && !options.include.is_empty() {
        return Err(Error::other("nothing in this snapshot matches the paths to restore"));
    }

    let mut outcome = RestoreOutcome::default();
    // One name this system cannot hold must not cost the rest of the restore.
    selected.retain(|entry| {
        let representable = is_representable(&entry.path);
        if !representable {
            outcome.fail(entry, "not a valid name here");
        }
        representable
    });
    // Nothing is written on behalf of a manifest that tries to escape.
    for entry in &selected {
        resolve_under(&options.target, &entry.path)?;
    }

    // Directories first, in path order, so that each exists before what is in
    // it. Links last, so that nothing can be written through one of them.
    selected.sort_by(|a, b| {
        let phase = |entry: &Entry| match entry.kind {
            EntryKind::Dir => 0,
            EntryKind::File => 1,
            EntryKind::Symlink => 2,
        };
        phase(a).cmp(&phase(b)).then_with(|| a.path.cmp(&b.path))
    });

    let planned_bytes = selected.iter().map(|e| e.size).sum();
    progress(RestoreProgress::Planned { entries: selected.len(), bytes: planned_bytes });

    std::fs::create_dir_all(&options.target)
        .path_context("create the restore target", &options.target)?;

    let mut directories = Directories { target: &options.target, checked: HashSet::new() };
    let mut cache = ChunkCache::new(CACHE_BYTES_LIMIT);
    let total = selected.len();
    // Directories this run created. Only these get their metadata reapplied: one
    // already in the target was left alone, and rewriting its permissions or
    // timestamps would be a change nobody asked for.
    let mut created: Vec<(&Entry, PathBuf)> = Vec::new();
    // What this run restored, by lower-case path.
    let mut restored: HashMap<String, PathBuf> = HashMap::new();

    for (index, entry) in selected.iter().enumerate() {
        let path = resolve_under(&options.target, &entry.path)?;

        if entry.kind == EntryKind::Dir {
            // Nobody else may look inside until its own permissions are back.
            let private = options.restore_metadata && entry.mode.is_some();
            match directories.create(&entry.path, private) {
                Ok(new) => {
                    outcome.dirs += 1;
                    if new {
                        created.push((entry, path));
                    }
                }
                Err(error) => outcome.fail(entry, error),
            }
            continue;
        }

        progress(RestoreProgress::File { path: entry.path.clone(), index, total });
        if let Some((parent, _)) = entry.path.rsplit_once('/')
            && let Err(error) = directories.create(parent, false)
        {
            outcome.fail(entry, error);
            continue;
        }

        if std::fs::symlink_metadata(&path).is_ok() {
            let earlier = restored.get(&entry.path.to_lowercase());
            if let Some(earlier) = earlier.filter(|earlier| is_same_file(earlier, &path)) {
                let earlier = earlier.file_name().unwrap_or_default().display();
                outcome.fail(entry, format!("this system cannot tell it apart from {earlier}"));
                continue;
            }
            if !options.overwrite {
                outcome.skipped += 1;
                continue;
            }
        }

        let result = match entry.kind {
            EntryKind::File => write_file(
                client,
                entry,
                &path,
                options.restore_metadata,
                &mut cache,
                &mut outcome,
                progress,
            ),
            _ => write_symlink(entry, &path),
        };
        match result {
            Ok(()) => {
                match entry.kind {
                    EntryKind::File => outcome.files += 1,
                    _ => outcome.symlinks += 1,
                }
                restored.insert(entry.path.to_lowercase(), path);
            }
            Err(error) => {
                let hopeless = is_hopeless(&error);
                outcome.fail(entry, error);
                if hopeless {
                    let left = total - index - 1;
                    outcome.failed += left as u64;
                    outcome.warnings.push(format!("stopped there, with {left} entries to go"));
                    break;
                }
            }
        }
    }

    if options.restore_metadata {
        // Applied last, deepest first: writing into a directory updates its
        // mtime, and a read-only directory cannot be written into.
        for (entry, path) in created.iter().rev() {
            if let Err(error) = apply_metadata(entry, path) {
                outcome.warnings.push(format!("could not set metadata on {}: {error}", entry.path));
            }
        }
    }

    Ok(outcome)
}

/// Whether the next file would only fail the same way.
fn is_hopeless(error: &Error) -> bool {
    match error {
        Error::Transport(_) | Error::UntrustedServer { .. } => true,
        Error::Server { status, .. } => matches!(status, 401 | 403),
        Error::Io { source, .. } => source.kind() == std::io::ErrorKind::StorageFull,
        _ => false,
    }
}

/// The directories below the restore target.
///
/// A link among them, whether it was already there or comes from the snapshot,
/// would lead out of the target, so nothing is ever written below one.
struct Directories<'a> {
    target: &'a Path,
    /// Known to be real directories.
    checked: HashSet<String>,
}

impl Directories<'_> {
    /// Makes sure a directory and those above it exist, and says whether it is
    /// new. A `private` one can only be opened by its owner for now.
    fn create(&mut self, portable: &str, private: bool) -> Result<bool> {
        if self.checked.contains(portable) {
            return Ok(false);
        }
        if let Some((parent, _)) = portable.rsplit_once('/') {
            self.create(parent, false)?;
        }
        let path = resolve_under(self.target, portable)?;
        let new = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Error::other(format!(
                    "{} is a link, and restoring through it could write outside the target",
                    path.display()
                )));
            }
            Ok(metadata) if metadata.is_dir() => false,
            Ok(_) => {
                return Err(Error::other(format!("{} is not a directory", path.display())));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                make_dir(&path, private).path_context("create", &path)?;
                true
            }
            Err(error) => return Err(error).path_context("look at", &path),
        };
        self.checked.insert(portable.to_string());
        Ok(new)
    }
}

fn make_dir(path: &Path, private: bool) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    #[cfg(not(unix))]
    let _ = private;
    builder.create(path)
}

/// Whether two paths that differ only in case name one file, as on most Macs
/// and Windows machines.
#[cfg(unix)]
fn is_same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_same_file(_: &Path, _: &Path) -> bool {
    true
}

/// Downloads a file beside its destination and then moves it there. So whatever
/// goes wrong, a file that is already there stays as it is.
fn write_file(
    client: &Client,
    entry: &Entry,
    path: &Path,
    restore_metadata: bool,
    cache: &mut ChunkCache,
    outcome: &mut RestoreOutcome,
    progress: &mut dyn FnMut(RestoreProgress),
) -> Result<()> {
    let temp = temp_path(path);
    let mut fetch = || -> Result<u64> {
        let private = restore_metadata && entry.mode.is_some();
        let mut file = create_new(&temp.0, private).path_context("create", &temp.0)?;
        let mut written = 0u64;
        for hash in &entry.chunks {
            let data = match cache.get(hash) {
                Some(data) => data,
                None => {
                    let data = std::sync::Arc::new(client.get_chunk(hash)?);
                    cache.insert(hash.clone(), data.clone());
                    data
                }
            };
            file.write_all(&data).path_context("write", &temp.0)?;
            written += data.len() as u64;
            progress(RestoreProgress::Wrote { bytes: data.len() as u64 });
        }
        Ok(written)
    };
    let written = fetch()?;
    if restore_metadata {
        // Worth a warning, but not the contents.
        if let Err(error) = apply_metadata(entry, &temp.0) {
            outcome.warnings.push(format!("could not set metadata on {}: {error}", entry.path));
        }
    }
    temp.move_to(path)?;
    outcome.bytes += written;
    Ok(())
}

fn create_new(path: &Path, private: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    options.open(path)
}

fn write_symlink(entry: &Entry, path: &Path) -> Result<()> {
    let target = entry
        .target
        .as_deref()
        .ok_or_else(|| Error::other(format!("symlink {} has no target", entry.path)))?;
    let temp = temp_path(path);
    create_symlink(target, &temp.0)?;
    temp.move_to(path)
}

#[cfg(unix)]
fn create_symlink(target: &str, path: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, path).path_context("create the symlink", path)
}

#[cfg(windows)]
fn create_symlink(target: &str, path: &Path) -> Result<()> {
    // Windows needs to know up front whether the link is to a directory, and
    // creating one at all requires Developer Mode or admin rights.
    let target_path = Path::new(target);
    let is_dir = path
        .parent()
        .map(|parent| parent.join(target_path))
        .map(|resolved| resolved.is_dir())
        .unwrap_or(false);
    let result = if is_dir {
        std::os::windows::fs::symlink_dir(target_path, path)
    } else {
        std::os::windows::fs::symlink_file(target_path, path)
    };
    result.path_context("create the symlink (Windows needs Developer Mode for this)", path)
}

#[cfg(not(any(unix, windows)))]
fn create_symlink(_target: &str, path: &Path) -> Result<()> {
    Err(Error::other(format!("this platform cannot create symlinks ({})", path.display())))
}

fn apply_metadata(entry: &Entry, path: &Path) -> Result<()> {
    if let Some(mtime) = entry.mtime {
        let time = filetime::FileTime::from_unix_time(mtime, 0);
        filetime::set_file_mtime(path, time).path_context("set the modification time on", path)?;
    }

    #[cfg(unix)]
    if let Some(mode) = entry.mode {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(safe_mode(entry.kind, mode)),
        )
        .path_context("set permissions on", path)?;
    }

    Ok(())
}

/// The permissions to put back.
///
/// Owners are not recorded, so a program that ran as its owner (setuid) would
/// now run as whoever restores it, which may well be root.
#[cfg(unix)]
fn safe_mode(kind: EntryKind, mode: u32) -> u32 {
    // Backups from Windows used to record folders as read-only, which there
    // means something else, and here that nobody can open them.
    if kind == EntryKind::Dir && mode & 0o111 == 0 { 0o755 } else { mode & 0o1777 }
}

/// A file or link being made beside its destination; removed again unless it
/// gets there.
struct TempPath(PathBuf);

impl TempPath {
    fn move_to(self, path: &Path) -> Result<()> {
        std::fs::rename(&self.0, path).path_context("move the restored file into place at", path)
        // Dropping `self` finds nothing to remove after this.
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A short name, since the longest names a file system allows leave no room to
/// add anything.
fn temp_path(path: &Path) -> TempPath {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    TempPath(path.with_file_name(format!(".easybackup-{}-{counter}.part", std::process::id())))
}

/// Bounded most-recently-used cache of chunk contents.
struct ChunkCache {
    entries: HashMap<String, std::sync::Arc<Vec<u8>>>,
    order: VecDeque<String>,
    bytes: usize,
    limit: usize,
}

impl ChunkCache {
    fn new(limit: usize) -> Self {
        Self { entries: HashMap::new(), order: VecDeque::new(), bytes: 0, limit }
    }

    fn get(&self, hash: &str) -> Option<std::sync::Arc<Vec<u8>>> {
        self.entries.get(hash).cloned()
    }

    fn insert(&mut self, hash: String, data: std::sync::Arc<Vec<u8>>) {
        if data.len() > self.limit {
            return;
        }
        while self.bytes + data.len() > self.limit {
            match self.order.pop_front() {
                Some(oldest) => {
                    if let Some(evicted) = self.entries.remove(&oldest) {
                        self.bytes -= evicted.len();
                    }
                }
                None => break,
            }
        }
        self.bytes += data.len();
        self.order.push_back(hash.clone());
        self.entries.insert(hash, data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_evicts_oldest_first_and_stays_within_its_limit() {
        let mut cache = ChunkCache::new(10);
        cache.insert("a".into(), std::sync::Arc::new(vec![0; 6]));
        cache.insert("b".into(), std::sync::Arc::new(vec![0; 6]));
        assert!(cache.get("a").is_none(), "the older entry should have been evicted");
        assert!(cache.get("b").is_some());
        assert!(cache.bytes <= 10);
    }

    #[test]
    fn oversized_chunks_are_not_cached() {
        let mut cache = ChunkCache::new(4);
        cache.insert("big".into(), std::sync::Arc::new(vec![0; 100]));
        assert!(cache.get("big").is_none());
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn temp_paths_sit_next_to_the_target_and_are_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x".repeat(255));
        let temp = temp_path(&path);
        assert_eq!(temp.0.parent(), path.parent());
        std::fs::write(&temp.0, b"").unwrap();
        drop(temp);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn permissions_that_borrow_the_owner_are_not_put_back() {
        assert_eq!(safe_mode(EntryKind::File, 0o6755), 0o755);
        assert_eq!(safe_mode(EntryKind::Dir, 0o1777), 0o1777);
        assert_eq!(safe_mode(EntryKind::File, 0o444), 0o444);
        assert_eq!(safe_mode(EntryKind::Dir, 0o444), 0o755);
    }
}
