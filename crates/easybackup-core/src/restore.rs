//! Rebuilding files from a snapshot manifest.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};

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
    pub warnings: Vec<String>,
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
        .filter(|entry| options.include.is_empty() || options.include.matches(&entry.path))
        .collect();
    selected.sort_by(|a, b| a.path.cmp(&b.path));

    let mut outcome = RestoreOutcome::default();
    // One name this system cannot hold must not cost the rest of the restore.
    selected.retain(|entry| {
        let representable = is_representable(&entry.path);
        if !representable {
            outcome.warnings.push(format!("skipped {}: not a valid name here", entry.path));
        }
        representable
    });

    let planned_bytes = selected.iter().map(|e| e.size).sum();
    progress(RestoreProgress::Planned { entries: selected.len(), bytes: planned_bytes });

    std::fs::create_dir_all(&options.target)
        .path_context("create the restore target", &options.target)?;

    let mut cache = ChunkCache::new(CACHE_BYTES_LIMIT);
    let total = selected.len();

    // Entries this run actually created, in path order. Only these get their
    // metadata reapplied: something already in the target was left alone, and
    // rewriting its permissions or timestamps would be a change nobody asked for.
    let mut restored: Vec<(&Entry, PathBuf)> = Vec::new();

    // Directories first, in path order, so parents exist before their children.
    for entry in selected.iter().filter(|e| e.kind == EntryKind::Dir) {
        let path = resolve_under(&options.target, &entry.path)?;
        let existed = path.exists();
        match std::fs::create_dir_all(&path) {
            Ok(()) => {
                outcome.dirs += 1;
                if !existed {
                    restored.push((entry, path));
                }
            }
            Err(error) => {
                outcome.warnings.push(format!("could not create {}: {error}", path.display()))
            }
        }
    }

    for (index, entry) in selected.iter().enumerate() {
        if entry.kind == EntryKind::Dir {
            continue;
        }
        progress(RestoreProgress::File { path: entry.path.clone(), index, total });

        let path = resolve_under(&options.target, &entry.path)?;
        if let Some(parent) = path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            outcome.warnings.push(format!("could not create {}: {error}", parent.display()));
            continue;
        }

        if std::fs::symlink_metadata(&path).is_ok() {
            if !options.overwrite {
                outcome.skipped += 1;
                continue;
            }
            if let Err(error) = remove_existing(&path) {
                outcome.warnings.push(format!("could not replace {}: {error}", path.display()));
                continue;
            }
        }

        let result = match entry.kind {
            EntryKind::File => write_file(client, entry, &path, &mut cache, &mut outcome, progress),
            EntryKind::Symlink => write_symlink(entry, &path),
            EntryKind::Dir => unreachable!("directories were handled above"),
        };

        match result {
            Ok(()) => {
                match entry.kind {
                    EntryKind::File => outcome.files += 1,
                    EntryKind::Symlink => outcome.symlinks += 1,
                    EntryKind::Dir => {}
                }
                restored.push((entry, path));
            }
            Err(error) => {
                outcome.warnings.push(format!("could not restore {}: {error}", entry.path))
            }
        }
    }

    if options.restore_metadata {
        // Applied last, deepest first: writing into a directory updates its
        // mtime, and a read-only directory cannot be written into.
        restored.sort_by(|(a, _), (b, _)| a.path.cmp(&b.path));
        for (entry, path) in restored.iter().rev() {
            if entry.kind == EntryKind::Symlink {
                continue; // Metadata belongs to the link target, not the link.
            }
            if let Err(error) = apply_metadata(entry, path) {
                outcome.warnings.push(format!("could not set metadata on {}: {error}", entry.path));
            }
        }
    }

    Ok(outcome)
}

fn write_file(
    client: &Client,
    entry: &Entry,
    path: &Path,
    cache: &mut ChunkCache,
    outcome: &mut RestoreOutcome,
    progress: &mut dyn FnMut(RestoreProgress),
) -> Result<()> {
    // Write beside the destination and rename, so an interrupted restore never
    // leaves a half-written file where the real one should be.
    let temp = temp_path(path);
    let mut file = std::fs::File::create(&temp).path_context("create", &temp)?;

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
        file.write_all(&data).path_context("write", &temp)?;
        written += data.len() as u64;
        progress(RestoreProgress::Wrote { bytes: data.len() as u64 });
    }
    file.flush().path_context("flush", &temp)?;
    drop(file);

    std::fs::rename(&temp, path).path_context("move the restored file into place at", path)?;
    outcome.bytes += written;
    Ok(())
}

fn write_symlink(entry: &Entry, path: &Path) -> Result<()> {
    let target = entry
        .target
        .as_deref()
        .ok_or_else(|| Error::other(format!("symlink {} has no target", entry.path)))?;
    create_symlink(target, path)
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
    #[cfg(unix)]
    if let Some(mode) = entry.mode {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .path_context("set permissions on", path)?;
    }

    if let Some(mtime) = entry.mtime {
        let time = filetime::FileTime::from_unix_time(mtime, 0);
        filetime::set_file_mtime(path, time).path_context("set the modification time on", path)?;
    }

    #[cfg(not(unix))]
    let _ = entry;

    Ok(())
}

fn remove_existing(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        // A directory already in the right place is fine; keep its contents.
        Ok(())
    } else {
        std::fs::remove_file(path)
    }
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".easybackup-part");
    path.with_file_name(name)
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
    fn temp_paths_sit_next_to_the_target() {
        let path = Path::new("/restore/dir/file.txt");
        assert_eq!(temp_path(path), Path::new("/restore/dir/file.txt.easybackup-part"));
    }
}
