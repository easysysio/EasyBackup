//! Walking a directory, chunking it and pushing the result to the server.

use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::chunker::{ChunkConfig, Chunker, hash_chunk};
use crate::client::Client;
use crate::error::{Error, IoContext, Result};
use crate::manifest::{
    Entry, EntryKind, PROTOCOL_VERSION, Snapshot, SnapshotSummary, Stats, validate_repo_name,
};
use crate::pattern::PatternSet;
use crate::protocol::MAX_CHECKED_CHUNKS;
use crate::util::{hostname, now_rfc3339, unix_mtime};

/// Upload queue size. Chunks wait here so that presence can be checked in
/// batches instead of one round trip per chunk.
const PENDING_BYTES_LIMIT: usize = 32 * 1024 * 1024;
const PENDING_CHUNKS_LIMIT: usize = 512;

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
    let scanned_bytes: u64 = scanned
        .iter()
        .filter(|e| e.kind == EntryKind::File)
        .filter_map(|e| std::fs::symlink_metadata(&e.absolute).ok().map(|m| m.len()))
        .sum();
    progress(Progress::Scanned { entries: scanned.len(), bytes: scanned_bytes });

    let client = &client.patient();
    let mut uploader = Uploader::new(client, &options.repo, options.dry_run);
    let mut entries = Vec::with_capacity(scanned.len());
    let mut stats = Stats::default();
    let mut distinct_chunks = HashSet::new();
    let total = scanned.len();

    for (index, item) in scanned.into_iter().enumerate() {
        progress(Progress::File { path: item.portable.clone(), index, total });

        let metadata = match std::fs::symlink_metadata(&item.absolute) {
            Ok(metadata) => metadata,
            Err(error) => {
                warnings.push(format!("skipped {}: {error}", item.absolute.display()));
                continue;
            }
        };

        let mut entry = Entry {
            path: item.portable.clone(),
            kind: item.kind,
            size: 0,
            mode: file_mode(&metadata),
            mtime: unix_mtime(&metadata),
            chunks: Vec::new(),
            target: None,
        };

        match item.kind {
            EntryKind::Dir => stats.dirs += 1,
            EntryKind::Symlink => {
                match std::fs::read_link(&item.absolute) {
                    Ok(target) => entry.target = Some(target.to_string_lossy().into_owned()),
                    Err(error) => {
                        warnings.push(format!("skipped {}: {error}", item.absolute.display()));
                        continue;
                    }
                }
                stats.symlinks += 1;
            }
            EntryKind::File => {
                let file = match File::open(&item.absolute) {
                    Ok(file) => file,
                    Err(error) => {
                        warnings.push(format!("skipped {}: {error}", item.absolute.display()));
                        continue;
                    }
                };
                let mut chunker = Chunker::new(BufReader::new(file), options.chunking);
                let mut unreadable = false;
                loop {
                    match chunker.next_chunk() {
                        Ok(None) => break,
                        Ok(Some(chunk)) => {
                            let hash = hash_chunk(&chunk);
                            entry.size += chunk.len() as u64;
                            stats.chunks += 1;
                            distinct_chunks.insert(hash.clone());
                            let before = uploader.uploaded_bytes;
                            uploader.offer(hash.clone(), chunk)?;
                            if uploader.uploaded_bytes > before {
                                progress(Progress::Uploaded {
                                    bytes: uploader.uploaded_bytes - before,
                                });
                            }
                            entry.chunks.push(hash);
                        }
                        Err(error) => {
                            // Half a file is worse than none: restoring a
                            // truncated copy over a good one loses data.
                            warnings.push(format!("skipped {}: {error}", item.absolute.display()));
                            unreadable = true;
                            break;
                        }
                    }
                }
                if unreadable {
                    continue;
                }
                stats.files += 1;
                stats.total_bytes += entry.size;
            }
        }

        entries.push(entry);
    }

    let before = uploader.uploaded_bytes;
    uploader.flush()?;
    if uploader.uploaded_bytes > before {
        progress(Progress::Uploaded { bytes: uploader.uploaded_bytes - before });
    }

    stats.unique_chunks = distinct_chunks.len() as u64;
    stats.uploaded_bytes = uploader.uploaded_bytes;

    let snapshot = Snapshot {
        id: String::new(), // assigned by the server
        repo: options.repo.clone(),
        hostname: hostname(),
        root: root.to_string_lossy().into_owned(),
        created_at: now_rfc3339(),
        tags: options.tags.clone(),
        entries,
        stats,
        protocol: PROTOCOL_VERSION,
    };

    if options.dry_run {
        let mut summary = snapshot.summary();
        summary.id = "dry-run".into();
        return Ok(BackupOutcome { summary, warnings });
    }

    progress(Progress::Storing);
    let summary = client.create_snapshot(&snapshot)?;
    Ok(BackupOutcome { summary, warnings })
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
            .to_string_lossy()
            .into_owned();
        return Ok((parent, Some(name)));
    }
    Err(Error::other(format!("{} is neither a file nor a directory", source.display())))
}

struct ScannedEntry {
    portable: String,
    absolute: PathBuf,
    kind: EntryKind,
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
    let mut queue = vec![(root.to_path_buf(), String::new())];

    while let Some((dir, prefix)) = queue.pop() {
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(read_dir) => read_dir,
            // An unreadable subdirectory is worth a warning. An unreadable root
            // would store an empty snapshot and call it a backup.
            Err(error) if dir == root => {
                return Err(error).path_context("read the directory", &dir);
            }
            Err(error) => {
                warnings.push(format!("skipped {}: {error}", dir.display()));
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

            let kind = if metadata.file_type().is_symlink() && !follow_symlinks {
                EntryKind::Symlink
            } else if follow_symlinks && metadata.file_type().is_symlink() {
                match std::fs::metadata(&child) {
                    Ok(target) if target.is_dir() => EntryKind::Dir,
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

            if kind == EntryKind::Dir {
                queue.push((child.clone(), portable.clone()));
            }
            out.push(ScannedEntry { portable, absolute: child, kind });
        }
    }

    out.sort_by(|a, b| a.portable.cmp(&b.portable));
    Ok(out)
}

#[cfg(unix)]
fn file_mode(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn file_mode(metadata: &std::fs::Metadata) -> Option<u32> {
    // Windows has no mode bits; record read-only so a restore can honour it.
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
        }
    }

    fn offer(&mut self, hash: String, data: Vec<u8>) -> Result<()> {
        if self.dry_run || self.known_present.contains(&hash) {
            return Ok(());
        }
        self.pending_bytes += data.len();
        self.pending.push((hash, data));
        if self.pending.len() >= PENDING_CHUNKS_LIMIT || self.pending_bytes >= PENDING_BYTES_LIMIT {
            self.flush()?;
        }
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
}
