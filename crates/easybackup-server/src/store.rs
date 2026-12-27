//! On-disk storage: deduplicated chunks plus one manifest per snapshot.
//!
//! ```text
//! <data>/objects/<first two hex digits>/<hash>   chunk contents
//! <data>/repos/<repo>/snapshots/<id>.json        full manifest
//! <data>/repos/<repo>/index/<id>.json            summary, for cheap listings
//! <data>/tmp/                                    staging for atomic writes
//! ```
//!
//! Nothing here needs a database: chunk names are their own content addresses,
//! so writes are idempotent and two clients uploading the same chunk race
//! harmlessly.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use easybackup_core::manifest::{Snapshot, SnapshotSummary, validate_hash, validate_repo_name};
use easybackup_core::protocol::{GcReport, RepoInfo, ServerStats};
use easybackup_core::util::new_snapshot_id;

/// Chunks a client uploaded or was told about this recently are never collected,
/// so a backup in progress keeps its chunks until its manifest arrives. A first
/// backup can take many hours, hence a whole day.
const GC_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// Chunks older than this have their age reset when a client relies on them.
/// Well under [`GC_GRACE`], but long enough that hourly backups rarely write.
const REFRESH_AFTER: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0} was not found")]
    NotFound(String),

    #[error("{0}")]
    Invalid(String),

    #[error(
        "the snapshot refers to {0} chunk(s) this server does not hold; run the backup again to \
         upload them"
    )]
    MissingChunks(usize),

    #[error("chunk contents do not match the address they were uploaded under")]
    HashMismatch,

    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("stored data at {path} is corrupt: {source}")]
    Corrupt {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

type Result<T> = std::result::Result<T, StoreError>;

fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> StoreError {
    move |source| StoreError::Io { context: context.into(), source }
}

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    /// Held for reading by writers and for writing by garbage collection.
    gc_lock: RwLock<()>,
    temp_counter: AtomicU64,
}

impl Store {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        for dir in ["objects", "repos", "tmp"] {
            let path = root.join(dir);
            std::fs::create_dir_all(&path)
                .map_err(io(format!("could not create {}", path.display())))?;
        }
        // Staging files from a previous run are orphans; nothing references them.
        if let Ok(entries) = std::fs::read_dir(root.join("tmp")) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        Ok(Self { root, gc_lock: RwLock::new(()), temp_counter: AtomicU64::new(0) })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    // ---- chunks -----------------------------------------------------------

    fn object_path(&self, hash: &str) -> PathBuf {
        self.root.join("objects").join(&hash[..2]).join(hash)
    }

    pub fn has_chunk(&self, hash: &str) -> bool {
        validate_hash(hash).is_ok() && self.object_path(hash).exists()
    }

    /// Returns the subset of `hashes` the store does not hold.
    ///
    /// The client will not upload the others, so this is a promise to keep
    /// them: it restarts their grace period even if no snapshot refers to them.
    pub fn missing_chunks(&self, hashes: &[String]) -> Result<Vec<String>> {
        let _guard = self.gc_lock.read().unwrap_or_else(|e| e.into_inner());
        let mut missing = Vec::new();
        for hash in hashes {
            validate_hash(hash).map_err(|e| StoreError::Invalid(e.to_string()))?;
            if !self.refresh(&self.object_path(hash)) {
                missing.push(hash.clone());
            }
        }
        Ok(missing)
    }

    /// Restarts a chunk's grace period. False if the chunk is not there, or
    /// cannot be kept: having the client send it again is always safe.
    fn refresh(&self, path: &Path) -> bool {
        let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) else {
            return false;
        };
        let now = SystemTime::now();
        if now.duration_since(modified).is_ok_and(|age| age < REFRESH_AFTER) {
            return true;
        }
        let touched = std::fs::File::options()
            .append(true)
            .open(path)
            .and_then(|file| file.set_modified(now));
        if let Err(error) = &touched {
            tracing::warn!(path = %path.display(), %error, "could not refresh a chunk's age");
        }
        touched.is_ok()
    }

    /// Stores a chunk. Returns false if it was already present.
    pub fn put_chunk(&self, hash: &str, data: &[u8]) -> Result<bool> {
        validate_hash(hash).map_err(|e| StoreError::Invalid(e.to_string()))?;
        if blake3::hash(data).to_hex().as_str() != hash {
            return Err(StoreError::HashMismatch);
        }

        let _guard = self.gc_lock.read().unwrap_or_else(|e| e.into_inner());
        let path = self.object_path(hash);
        if self.refresh(&path) {
            return Ok(false);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(io(format!("could not create {}", parent.display())))?;
        }
        self.write_atomically(&path, data)?;
        Ok(true)
    }

    pub fn get_chunk(&self, hash: &str) -> Result<Vec<u8>> {
        validate_hash(hash).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let path = self.object_path(hash);
        std::fs::read(&path).map_err(|source| match source.kind() {
            std::io::ErrorKind::NotFound => StoreError::NotFound(format!("chunk {hash}")),
            _ => StoreError::Io { context: format!("could not read {}", path.display()), source },
        })
    }

    // ---- snapshots --------------------------------------------------------

    fn repo_dir(&self, repo: &str) -> Result<PathBuf> {
        validate_repo_name(repo).map_err(|e| StoreError::Invalid(e.to_string()))?;
        Ok(self.root.join("repos").join(repo))
    }

    /// Stores a manifest, assigning it a fresh id.
    pub fn create_snapshot(&self, repo: &str, mut snapshot: Snapshot) -> Result<SnapshotSummary> {
        let dir = self.repo_dir(repo)?;
        if snapshot.repo != repo {
            return Err(StoreError::Invalid(format!(
                "manifest is for repository `{}` but was posted to `{repo}`",
                snapshot.repo
            )));
        }
        for hash in snapshot.chunk_hashes() {
            validate_hash(hash).map_err(|e| StoreError::Invalid(e.to_string()))?;
        }

        let _guard = self.gc_lock.read().unwrap_or_else(|e| e.into_inner());

        // A snapshot that cannot be restored must not look like a good backup.
        let distinct: HashSet<&str> = snapshot.chunk_hashes().collect();
        let missing = distinct.iter().filter(|hash| !self.has_chunk(hash)).count();
        if missing > 0 {
            return Err(StoreError::MissingChunks(missing));
        }

        std::fs::create_dir_all(dir.join("snapshots"))
            .map_err(io(format!("could not create {}", dir.display())))?;
        std::fs::create_dir_all(dir.join("index"))
            .map_err(io(format!("could not create {}", dir.display())))?;

        snapshot.id = new_snapshot_id();
        while dir.join("snapshots").join(format!("{}.json", snapshot.id)).exists() {
            snapshot.id = new_snapshot_id();
        }

        let summary = snapshot.summary();
        // The manifest lands first: an index entry without a manifest would
        // show a snapshot that cannot be restored.
        self.write_atomically(
            &dir.join("snapshots").join(format!("{}.json", snapshot.id)),
            &serde_json::to_vec(&snapshot).map_err(|source| StoreError::Corrupt {
                path: "the manifest being stored".into(),
                source,
            })?,
        )?;
        self.write_atomically(
            &dir.join("index").join(format!("{}.json", summary.id)),
            &serde_json::to_vec(&summary).map_err(|source| StoreError::Corrupt {
                path: "the summary being stored".into(),
                source,
            })?,
        )?;

        Ok(summary)
    }

    pub fn get_snapshot(&self, repo: &str, id: &str) -> Result<Snapshot> {
        let path = self.snapshot_path(repo, id)?;
        let bytes = std::fs::read(&path).map_err(|source| match source.kind() {
            std::io::ErrorKind::NotFound => StoreError::NotFound(format!("snapshot {id}")),
            _ => StoreError::Io { context: format!("could not read {}", path.display()), source },
        })?;
        serde_json::from_slice(&bytes)
            .map_err(|source| StoreError::Corrupt { path: path.display().to_string(), source })
    }

    pub fn delete_snapshot(&self, repo: &str, id: &str) -> Result<()> {
        let path = self.snapshot_path(repo, id)?;
        let dir = self.repo_dir(repo)?;
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(format!("snapshot {id}")));
            }
            Err(source) => {
                return Err(StoreError::Io {
                    context: format!("could not delete {}", path.display()),
                    source,
                });
            }
        }
        let _ = std::fs::remove_file(dir.join("index").join(format!("{id}.json")));
        Ok(())
    }

    /// Summaries for one repository, newest first.
    pub fn list_snapshots(&self, repo: &str) -> Result<Vec<SnapshotSummary>> {
        let dir = self.repo_dir(repo)?;
        let index = dir.join("index");
        if !index.exists() {
            if dir.exists() {
                return Ok(Vec::new());
            }
            return Err(StoreError::NotFound(format!("repository {repo}")));
        }

        let mut summaries = Vec::new();
        let entries =
            std::fs::read_dir(&index).map_err(io(format!("could not list {}", index.display())))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            match std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
                Some(summary) => summaries.push(summary),
                None => {
                    tracing::warn!(path = %path.display(), "ignoring unreadable snapshot index entry")
                }
            }
        }
        sort_newest_first(&mut summaries);
        Ok(summaries)
    }

    /// Summaries across every repository, newest first.
    pub fn list_all_snapshots(&self) -> Result<Vec<SnapshotSummary>> {
        let mut summaries = Vec::new();
        for repo in self.repo_names()? {
            summaries.extend(self.list_snapshots(&repo)?);
        }
        sort_newest_first(&mut summaries);
        Ok(summaries)
    }

    fn snapshot_path(&self, repo: &str, id: &str) -> Result<PathBuf> {
        let dir = self.repo_dir(repo)?;
        if id.is_empty()
            || id.len() > 64
            || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(StoreError::Invalid(format!("`{id}` is not a valid snapshot id")));
        }
        Ok(dir.join("snapshots").join(format!("{id}.json")))
    }

    // ---- repositories and totals -----------------------------------------

    fn repo_names(&self) -> Result<Vec<String>> {
        let repos = self.root.join("repos");
        let mut names = Vec::new();
        let entries =
            std::fs::read_dir(&repos).map_err(io(format!("could not list {}", repos.display())))?;
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str()
                && validate_repo_name(name).is_ok()
            {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Whether anything was ever stored in a repository.
    pub fn has_repo(&self, repo: &str) -> Result<bool> {
        let dir = self.repo_dir(repo)?;
        dir.try_exists().map_err(io(format!("could not look for {}", dir.display())))
    }

    pub fn repos(&self) -> Result<Vec<RepoInfo>> {
        let mut repos = Vec::new();
        for name in self.repo_names()? {
            let snapshots = self.list_snapshots(&name)?;
            repos.push(RepoInfo {
                // Known to the credentials, not to the storage.
                owner: None,
                latest_snapshot: snapshots.first().map(|s| s.created_at.clone()),
                snapshots: snapshots.len() as u64,
                name,
            });
        }
        Ok(repos)
    }

    pub fn stats(&self) -> Result<ServerStats> {
        let repos = self.repos()?;
        let (objects, object_bytes) =
            self.walk_objects(|_, metadata, totals: &mut (u64, u64)| {
                totals.0 += 1;
                totals.1 += metadata.len();
            })?;
        Ok(ServerStats {
            repos: repos.len() as u64,
            snapshots: repos.iter().map(|r| r.snapshots).sum(),
            objects,
            object_bytes,
        })
    }

    /// Deletes chunks no snapshot references.
    ///
    /// Takes the write side of the store lock, so uploads and manifest writes
    /// wait for it; chunks younger than [`GC_GRACE`] are spared so that a
    /// backup still in flight keeps the chunks it is counting on.
    pub fn collect_garbage(&self) -> Result<GcReport> {
        let _guard = self.gc_lock.write().unwrap_or_else(|e| e.into_inner());

        let mut referenced: HashSet<String> = HashSet::new();
        for repo in self.repo_names()? {
            for summary in self.list_snapshots(&repo)? {
                let snapshot = self.get_snapshot(&repo, &summary.id)?;
                referenced.extend(snapshot.chunk_hashes().map(str::to_string));
            }
        }

        let cutoff = SystemTime::now() - GC_GRACE;
        let mut report = GcReport::default();
        let mut doomed: Vec<(PathBuf, u64)> = Vec::new();

        self.walk_objects(|path: &Path, metadata: &std::fs::Metadata, _: &mut ()| {
            let name = match path.file_name().and_then(|n| n.to_str()) {
                Some(name) => name,
                None => return,
            };
            if referenced.contains(name) {
                report.kept_objects += 1;
                return;
            }
            let fresh = metadata.modified().map(|time| time > cutoff).unwrap_or(true);
            if fresh {
                report.kept_objects += 1;
            } else {
                doomed.push((path.to_path_buf(), metadata.len()));
            }
        })?;

        for (path, size) in doomed {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    report.removed_objects += 1;
                    report.freed_bytes += size;
                }
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "could not remove unreferenced chunk");
                    report.kept_objects += 1;
                }
            }
        }
        Ok(report)
    }

    fn walk_objects<T: Default>(
        &self,
        mut visit: impl FnMut(&Path, &std::fs::Metadata, &mut T),
    ) -> Result<T> {
        let objects = self.root.join("objects");
        let mut accumulator = T::default();
        let shards = std::fs::read_dir(&objects)
            .map_err(io(format!("could not list {}", objects.display())))?;
        for shard in shards.flatten() {
            if !shard.path().is_dir() {
                continue;
            }
            let entries = match std::fs::read_dir(shard.path()) {
                Ok(entries) => entries,
                Err(error) => {
                    tracing::warn!(path = %shard.path().display(), %error, "could not list shard");
                    continue;
                }
            };
            for entry in entries.flatten() {
                if let Ok(metadata) = entry.metadata()
                    && metadata.is_file()
                {
                    visit(&entry.path(), &metadata, &mut accumulator);
                }
            }
        }
        Ok(accumulator)
    }

    /// Writes through a staging file so readers never observe a partial file.
    fn write_atomically(&self, path: &Path, data: &[u8]) -> Result<()> {
        let counter = self.temp_counter.fetch_add(1, Ordering::Relaxed);
        let temp = self.root.join("tmp").join(format!("{}-{counter}.part", std::process::id()));
        std::fs::write(&temp, data).map_err(io(format!("could not write {}", temp.display())))?;
        match std::fs::rename(&temp, path) {
            Ok(()) => Ok(()),
            Err(source) => {
                let _ = std::fs::remove_file(&temp);
                Err(StoreError::Io {
                    context: format!("could not move data into {}", path.display()),
                    source,
                })
            }
        }
    }
}

/// Orders snapshots by when they were taken, newest first.
///
/// Ids carry a timestamp but only to the second, and two backups can finish
/// inside the same second, so the recorded instant decides and the id is only
/// a tie-breaker. Manifests with an unreadable timestamp sort last rather than
/// disappearing from the listing.
fn sort_newest_first(summaries: &mut [SnapshotSummary]) {
    summaries.sort_by_cached_key(|summary| {
        (
            std::cmp::Reverse(summary.created_at.parse::<jiff::Timestamp>().ok()),
            std::cmp::Reverse(summary.id.clone()),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use easybackup_core::manifest::{Entry, EntryKind, PROTOCOL_VERSION, Stats};

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        (dir, store)
    }

    fn snapshot(repo: &str, chunks: Vec<String>) -> Snapshot {
        Snapshot {
            id: String::new(),
            repo: repo.into(),
            hostname: "test".into(),
            root: "/data".into(),
            created_at: easybackup_core::util::now_rfc3339(),
            tags: vec![],
            entries: vec![Entry {
                path: "file.bin".into(),
                kind: EntryKind::File,
                size: 3,
                mode: None,
                mtime: None,
                chunks,
                target: None,
            }],
            stats: Stats::default(),
            protocol: PROTOCOL_VERSION,
        }
    }

    #[test]
    fn chunks_round_trip_and_deduplicate() {
        let (_dir, store) = store();
        let data = b"hello".to_vec();
        let hash = blake3::hash(&data).to_hex().to_string();

        assert_eq!(store.missing_chunks(std::slice::from_ref(&hash)).unwrap(), vec![hash.clone()]);
        assert!(store.put_chunk(&hash, &data).unwrap(), "first upload stores the chunk");
        assert!(!store.put_chunk(&hash, &data).unwrap(), "second upload is a no-op");
        assert_eq!(store.get_chunk(&hash).unwrap(), data);
        assert!(store.missing_chunks(&[hash]).unwrap().is_empty());
    }

    #[test]
    fn a_chunk_that_does_not_match_its_address_is_rejected() {
        let (_dir, store) = store();
        let hash = blake3::hash(b"hello").to_hex().to_string();
        assert!(matches!(store.put_chunk(&hash, b"goodbye"), Err(StoreError::HashMismatch)));
        assert!(!store.has_chunk(&hash));
    }

    #[test]
    fn hostile_names_are_refused() {
        let (_dir, store) = store();
        assert!(matches!(store.get_chunk("../../etc/passwd"), Err(StoreError::Invalid(_))));
        assert!(matches!(store.list_snapshots("../.."), Err(StoreError::Invalid(_))));
        assert!(matches!(store.get_snapshot("repo", "../secret"), Err(StoreError::Invalid(_))));
    }

    #[test]
    fn snapshots_are_listed_newest_first() {
        let (_dir, store) = store();
        let mut older = snapshot("laptop", vec![]);
        older.created_at = "2026-01-01T00:00:00Z".into();
        let mut newer = snapshot("laptop", vec![]);
        newer.created_at = "2026-06-01T12:00:00Z".into();

        // Stored oldest last, so the listing cannot be right by accident.
        let newer = store.create_snapshot("laptop", newer).unwrap();
        let older = store.create_snapshot("laptop", older).unwrap();

        let listed = store.list_snapshots("laptop").unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, newer.id);
        assert_eq!(listed[1].id, older.id);
        assert_eq!(store.get_snapshot("laptop", &older.id).unwrap().id, older.id);
    }

    #[test]
    fn snapshots_taken_in_the_same_second_keep_a_stable_order() {
        let (_dir, store) = store();
        // Ids only resolve to the second, so two backups finishing together
        // must still come back in a deterministic order.
        let mut first = snapshot("laptop", vec![]);
        first.created_at = "2026-01-01T00:00:00Z".into();
        let mut second = snapshot("laptop", vec![]);
        second.created_at = "2026-01-01T00:00:00Z".into();

        let first = store.create_snapshot("laptop", first).unwrap();
        let second = store.create_snapshot("laptop", second).unwrap();

        let ids: Vec<String> =
            store.list_snapshots("laptop").unwrap().into_iter().map(|s| s.id).collect();
        let mut expected = vec![first.id, second.id];
        expected.sort_by(|a, b| b.cmp(a));
        assert_eq!(ids, expected);
    }

    #[test]
    fn deleting_a_snapshot_removes_it_from_listings() {
        let (_dir, store) = store();
        let summary = store.create_snapshot("laptop", snapshot("laptop", vec![])).unwrap();
        store.delete_snapshot("laptop", &summary.id).unwrap();
        assert!(store.list_snapshots("laptop").unwrap().is_empty());
        assert!(matches!(
            store.delete_snapshot("laptop", &summary.id),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn a_manifest_posted_to_the_wrong_repository_is_rejected() {
        let (_dir, store) = store();
        let result = store.create_snapshot("laptop", snapshot("desktop", vec![]));
        assert!(matches!(result, Err(StoreError::Invalid(_))));
    }

    #[test]
    fn garbage_collection_keeps_referenced_and_recent_chunks() {
        let (_dir, store) = store();
        let referenced = b"keep me".to_vec();
        let referenced_hash = blake3::hash(&referenced).to_hex().to_string();
        let orphan = b"drop me".to_vec();
        let orphan_hash = blake3::hash(&orphan).to_hex().to_string();

        store.put_chunk(&referenced_hash, &referenced).unwrap();
        store.put_chunk(&orphan_hash, &orphan).unwrap();
        store.create_snapshot("laptop", snapshot("laptop", vec![referenced_hash.clone()])).unwrap();

        // Both chunks were just written, so the grace period protects them.
        let report = store.collect_garbage().unwrap();
        assert_eq!(report.removed_objects, 0);
        assert_eq!(report.kept_objects, 2);

        // Age the orphan past the grace period.
        let old = filetime::FileTime::from_system_time(SystemTime::now() - GC_GRACE * 2);
        filetime::set_file_mtime(store.object_path(&orphan_hash), old).unwrap();
        filetime::set_file_mtime(store.object_path(&referenced_hash), old).unwrap();

        let report = store.collect_garbage().unwrap();
        assert_eq!(report.removed_objects, 1);
        assert_eq!(report.freed_bytes, orphan.len() as u64);
        assert!(store.has_chunk(&referenced_hash));
        assert!(!store.has_chunk(&orphan_hash));
    }

    #[test]
    fn a_chunk_a_client_was_told_about_survives_collection() {
        let (_dir, store) = store();
        let data = b"left over from a forgotten snapshot".to_vec();
        let hash = blake3::hash(&data).to_hex().to_string();
        store.put_chunk(&hash, &data).unwrap();
        let old = filetime::FileTime::from_system_time(SystemTime::now() - GC_GRACE * 2);
        filetime::set_file_mtime(store.object_path(&hash), old).unwrap();

        // A backup asks, hears "already here", and skips the upload...
        assert!(store.missing_chunks(std::slice::from_ref(&hash)).unwrap().is_empty());
        // ...so a collection before its manifest arrives must not take it away.
        assert_eq!(store.collect_garbage().unwrap().removed_objects, 0);
        store.create_snapshot("laptop", snapshot("laptop", vec![hash])).unwrap();
    }

    #[test]
    fn a_snapshot_with_missing_chunks_is_refused() {
        let (_dir, store) = store();
        let result = store.create_snapshot("laptop", snapshot("laptop", vec!["a".repeat(64)]));
        assert!(matches!(result, Err(StoreError::MissingChunks(1))), "{result:?}");
        assert!(store.repos().unwrap().is_empty());
    }

    #[test]
    fn stats_count_repositories_snapshots_and_objects() {
        let (_dir, store) = store();
        let data = b"content".to_vec();
        let hash = blake3::hash(&data).to_hex().to_string();
        store.put_chunk(&hash, &data).unwrap();
        store.create_snapshot("laptop", snapshot("laptop", vec![hash])).unwrap();
        store.create_snapshot("desktop", snapshot("desktop", vec![])).unwrap();

        let stats = store.stats().unwrap();
        assert_eq!(stats.repos, 2);
        assert_eq!(stats.snapshots, 2);
        assert_eq!(stats.objects, 1);
        assert_eq!(stats.object_bytes, data.len() as u64);
    }

    #[test]
    fn staging_files_from_a_crashed_run_are_cleared_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let stale = store.root().join("tmp").join("leftover.part");
        std::fs::write(&stale, b"junk").unwrap();
        drop(store);

        let _store = Store::open(dir.path()).unwrap();
        assert!(!stale.exists());
    }
}
