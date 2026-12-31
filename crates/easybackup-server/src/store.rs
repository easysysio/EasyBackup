//! On-disk storage: deduplicated chunks plus one manifest per snapshot.
//!
//! ```text
//! <data>/objects/<first two hex digits>/<hash>   chunk contents
//! <data>/packed/<first two hex digits>/<hash>    the same, compressed
//! <data>/repos/<repo>/snapshots/<id>.json        full manifest
//! <data>/repos/<repo>/index/<id>.json            summary, for cheap listings
//! <data>/tmp/                                    staging for atomic writes
//! <data>/damaged/<hash>                          chunks that no longer match
//! <data>/retention.json                          how many snapshots to keep
//! <data>/settings.json                           how to compress
//! ```
//!
//! Nothing here needs a database: chunk names are their own content addresses,
//! so writes are idempotent and two clients uploading the same chunk race
//! harmlessly.
//!
//! A chunk under `objects/` is taken to be whole for ever after, by every
//! machine, so none may get there before the disk really has it: a power cut
//! would leave an empty file that no later backup replaces. Waiting for the disk
//! after each chunk would make small files crawl, so chunks gather in `tmp/`, and
//! move in batches, at the latest before the snapshot that needs them.
//!
//! A chunk is compressed if that makes it smaller. Its address is the hash of
//! what is in it, not of the file, so clients need not know. Compressed ones have
//! a directory of their own because versions before 0.1.3 would take them for
//! damaged; this way those just do not see them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use crate::check::{Check, Progress};
use crate::history::{History, Size, today};
use easybackup_core::manifest::{Snapshot, SnapshotSummary, validate_hash, validate_repo_name};
use easybackup_core::protocol::{
    Compression, DamagedSnapshot, DiskSpace, GcReport, RepoInfo, RetentionRules, ServerSettings,
    ServerStats,
};
use easybackup_core::util::new_snapshot_id;

/// Chunks a client uploaded or was told about this recently are never collected,
/// so a backup in progress keeps its chunks until its manifest arrives. A first
/// backup can take many hours, hence a whole day.
const GC_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// Chunks older than this have their age reset when a client relies on them.
/// Well under [`GC_GRACE`], but long enough that hourly backups rarely write.
const REFRESH_AFTER: Duration = Duration::from_secs(6 * 60 * 60);

/// Staged chunks move to `objects/` once there are this many, or this much.
const STAGED_CHUNKS: usize = 2048;
const STAGED_BYTES: u64 = 64 * 1024 * 1024;

/// The levels of zstd. On one core of an Apple M2, these take in about 600, 150
/// and 8 MB a second, and make programs 46%, 40% and 36% of their size.
fn level(compression: Compression) -> i32 {
    match compression {
        Compression::Speed => 1,
        Compression::Balanced => 6,
        Compression::Size => 19,
    }
}

/// Where chunks are, as they came and compressed.
const CHUNK_DIRS: [&str; 2] = ["objects", "packed"];

/// More than this many days, weeks or months is a typing mistake.
const MAX_KEPT: u32 = 1000;

/// How many chunks a cleanup removes before it lets backups go on for a moment.
const GC_BATCH: usize = 1000;

/// How far back to look for a snapshot that a client sends again because it
/// never got the answer.
const RESENT_WITHIN: jiff::SignedDuration = jiff::SignedDuration::from_hours(12);

/// The disk is low with less than a tenth of it free, but a big one only with
/// less than this.
const LOW_SPACE: u64 = 100 * 1024 * 1024 * 1024;

/// How many files to wait for at once. Journals write them out together.
const SYNC_THREADS: usize = 16;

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

    #[error(
        "chunk {0} is damaged on the server's disk. It was set aside; if the file it belongs to \
         is unchanged, the next backup stores it again"
    )]
    Damaged(String),

    #[error(
        "the list of files in snapshot {id} is damaged on the server's disk, so it cannot be \
         restored; an administrator can only forget it"
    )]
    DamagedList { id: String, reason: String },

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
    staged: Mutex<Staged>,
    /// Held while staged chunks move, so that whoever needs them waits.
    settling: Mutex<()>,
    /// Held while a damaged chunk is set aside.
    damage: Mutex<()>,
    /// Held while a snapshot is stored, so that the same one is not stored twice.
    storing: Mutex<()>,
    /// Held while chunks are collected: two at once would only be in the way.
    collecting: Mutex<()>,
    settings: Mutex<ServerSettings>,
    history: History,
    /// Set when snapshots or chunks come or go, until they are measured again.
    changed: AtomicBool,
    /// The day of the last measurement.
    measured: Mutex<Option<jiff::civil::Date>>,
    /// What it found that cannot be restored; `None` before the first.
    damaged: Mutex<Option<Arc<Vec<DamagedSnapshot>>>>,
    check: Check,
}

/// Chunks that are in `tmp/`, by hash.
#[derive(Debug, Default)]
struct Staged {
    chunks: HashMap<String, (PathBuf, u64)>,
    bytes: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Makes sure that this is the only server using a data directory, until the
/// returned file is dropped. Two would take each other's chunks away.
///
/// A new directory is for this account only: it will hold everybody's files.
pub fn claim(root: &Path) -> Result<Option<File>> {
    if !root.exists() {
        if let Some(parent) = root.parent() {
            std::fs::create_dir_all(parent)
                .map_err(io(format!("could not create {}", parent.display())))?;
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(root).map_err(io(format!("could not create {}", root.display())))?;
    }
    let path = root.join("server.lock");
    let file = match File::options().create(true).truncate(false).write(true).open(&path) {
        Ok(file) => file,
        // Restoring needs no writing, so this is no reason not to start.
        Err(error) if is_full(&error) || error.kind() == ErrorKind::ReadOnlyFilesystem => {
            tracing::error!(path = %path.display(), %error, "this server cannot store anything");
            return Ok(None);
        }
        Err(source) => return Err(io(format!("could not open {}", path.display()))(source)),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Err(StoreError::Invalid(format!(
            "another easybackup-server is already using {}",
            root.display()
        ))),
        // Some network file systems have no locks.
        Err(TryLockError::Error(error)) => {
            tracing::warn!(path = %path.display(), %error, "cannot tell if another server uses this");
            Ok(None)
        }
    }
}

fn is_full(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
}

/// Whether the disk itself could not give back what was written to it. Other
/// failures, such as too many open files, say nothing about the data.
fn is_media_error(error: &std::io::Error) -> bool {
    let codes: &[i32] = if cfg!(windows) {
        &[23, 1117] // ERROR_CRC, ERROR_IO_DEVICE
    } else if cfg!(target_os = "linux") {
        &[5, 74, 117] // EIO, EBADMSG, EUCLEAN
    } else {
        &[5] // EIO
    };
    error.raw_os_error().is_some_and(|code| codes.contains(&code))
}

impl Store {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        for dir in CHUNK_DIRS.into_iter().chain(["repos", "tmp", "damaged"]) {
            let path = root.join(dir);
            std::fs::create_dir_all(&path)
                .map_err(io(format!("could not create {}", path.display())))?;
        }
        let store = Self {
            history: History::new(&root),
            check: Check::new(read_check(&root)),
            root,
            gc_lock: RwLock::new(()),
            temp_counter: AtomicU64::new(0),
            staged: Mutex::default(),
            settling: Mutex::default(),
            damage: Mutex::default(),
            storing: Mutex::default(),
            collecting: Mutex::default(),
            settings: Mutex::default(),
            changed: AtomicBool::default(),
            measured: Mutex::default(),
            damaged: Mutex::default(),
        };
        *lock(&store.settings) = store.read_settings();
        store.recover_staged()?;
        if !store.history.exists() {
            store.begin_history();
        }
        Ok(store)
    }

    /// Keeps the chunks a previous run had staged, for the client that already
    /// sent them and may still be waiting to go on. The rest are orphans.
    fn recover_staged(&self) -> Result<()> {
        let Ok(entries) = std::fs::read_dir(self.root.join("tmp")) else { return Ok(()) };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let hash = name.to_str().and_then(|n| n.split_once('-')).map(|(hash, _)| hash);
            if let Some(hash) = hash
                && let Ok(data) = std::fs::read(&path)
                && let size = data.len() as u64
                && contents(hash, data, is_packed(&path)).is_some()
            {
                self.stage(hash, path, size);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        // They stay staged, and restoring works all the same.
        if let Err(error) = self.settle() {
            tracing::error!(%error, "could not store chunks from before the start");
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The defaults if there are none, or they cannot be read: any will do to
    /// store data, so that is no reason to refuse backups.
    fn read_settings(&self) -> ServerSettings {
        let path = self.settings_path();
        match std::fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json).unwrap_or_else(|error| {
                tracing::error!(path = %path.display(), %error, "using the default settings");
                ServerSettings::default()
            }),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::error!(path = %path.display(), %error, "using the default settings");
                }
                ServerSettings::default()
            }
        }
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    pub fn settings(&self) -> ServerSettings {
        *lock(&self.settings)
    }

    /// What is stored already stays as it is.
    pub fn set_settings(&self, new: ServerSettings) -> Result<()> {
        let path = self.settings_path();
        let json = serde_json::to_vec_pretty(&new)
            .map_err(|source| StoreError::Corrupt { path: path.display().to_string(), source })?;
        let mut settings = lock(&self.settings);
        self.write_atomically(&path, &json)?;
        *settings = new;
        Ok(())
    }

    // ---- history ----------------------------------------------------------

    pub fn history(&self) -> &History {
        &self.history
    }

    fn begin_history(&self) {
        let begun = self.list_all_snapshots().map(|snapshots| self.history.begin(&snapshots));
        match begun {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "could not start the history"),
            Err(error) => tracing::warn!(%error, "could not start the history"),
        }
    }

    /// Whether [`measure`](Self::measure) would find something new.
    pub fn has_changed(&self) -> bool {
        self.changed.load(Ordering::Relaxed) || *lock(&self.measured) != Some(today())
    }

    /// The snapshots that cannot be restored in full, newest first. `None` until
    /// that is known.
    pub fn damaged_snapshots(&self) -> Option<Arc<Vec<DamagedSnapshot>>> {
        lock(&self.damaged).clone()
    }

    /// Notes how much space each repository takes, and would take without
    /// deduplication and compression, and which snapshots miss something. Reads
    /// every manifest.
    pub fn measure(&self) -> Result<()> {
        self.changed.store(false, Ordering::Relaxed);
        // For each chunk its size, and the last repository that it counted in.
        let mut chunks: HashMap<[u8; 32], (u64, usize)> = HashMap::new();
        let mut used_bytes = 0;
        self.walk_objects(|path, metadata, _: &mut ()| {
            used_bytes += metadata.len();
            if let Some(hash) = path.file_name().and_then(|name| to_bytes(name.to_str()?)) {
                chunks.entry(hash).or_default().0 += metadata.len();
            }
        })?;

        let mut sizes = BTreeMap::new();
        let mut damaged = Vec::new();
        // Whether chunks that are not among those are there by now.
        let mut arrived: HashMap<String, bool> = HashMap::new();
        for (number, repo) in (1..).zip(self.repo_names()?) {
            let mut size = Size::default();
            for id in self.snapshot_ids(&self.repo_dir(&repo)?)? {
                let snapshot = match self.get_snapshot(&repo, &id) {
                    Ok(snapshot) => snapshot,
                    // Deleted since it was listed.
                    Err(StoreError::NotFound(_)) => continue,
                    Err(StoreError::DamagedList { id, reason }) => {
                        tracing::error!(repo, snapshot = id, reason, "a list of files is damaged");
                        damaged.push(damaged_snapshot(&repo, id, None, None));
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "measuring without one snapshot");
                        continue;
                    }
                };
                let (mut files, mut example) = (0, None);
                for entry in &snapshot.entries {
                    size.backup_bytes = size.backup_bytes.saturating_add(entry.size);
                    let mut whole = true;
                    for hash in &entry.chunks {
                        match to_bytes(hash).and_then(|bytes| chunks.get_mut(&bytes)) {
                            Some((_, counted)) if *counted == number => {}
                            Some((bytes, counted)) => {
                                *counted = number;
                                size.used_bytes += *bytes;
                            }
                            None => {
                                whole &= *arrived
                                    .entry(hash.clone())
                                    .or_insert_with(|| self.has_chunk(hash));
                            }
                        }
                    }
                    if !whole {
                        files += 1;
                        example.get_or_insert(&entry.path);
                    }
                }
                // One that was deleted meanwhile may miss anything.
                if files > 0 && self.snapshot_path(&repo, &id)?.exists() {
                    let example = example.cloned();
                    damaged.push(damaged_snapshot(&repo, id, Some(files), example));
                }
            }
            sizes.insert(repo, size);
        }
        damaged.sort_by(|a, b| b.id.cmp(&a.id));
        *lock(&self.damaged) = Some(Arc::new(damaged));
        self.history.note_sizes(used_bytes, &sizes);
        *lock(&self.measured) = Some(today());
        Ok(())
    }

    // ---- check and disk ---------------------------------------------------

    pub fn check(&self) -> &Check {
        &self.check
    }

    pub(crate) fn write_check(&self, progress: &Progress) -> Result<()> {
        let json = serde_json::to_vec(progress).unwrap_or_default();
        let path = check_path(&self.root);
        let temp = path.with_extension("part");
        // Not worth waiting for the disk: after a power cut, the check starts over.
        std::fs::write(&temp, json)
            .and_then(|()| std::fs::rename(&temp, &path))
            .map_err(io(format!("could not write {}", path.display())))
    }

    /// The hashes of the chunks in the directories of that name.
    pub(crate) fn shard_chunks(&self, shard: &str) -> Result<BTreeSet<String>> {
        let mut hashes = BTreeSet::new();
        for dir in CHUNK_DIRS.map(|dir| self.root.join(dir).join(shard)) {
            let failed = || io(format!("could not list {}", dir.display()));
            let entries = match std::fs::read_dir(&dir) {
                // One comes with its first chunk. If all are gone, the disk is.
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    let parent = dir.parent().unwrap_or(&self.root);
                    std::fs::read_dir(parent)
                        .map_err(io(format!("could not list {}", parent.display())))?;
                    continue;
                }
                entries => entries.map_err(failed())?,
            };
            for entry in entries {
                let name = entry.map_err(failed())?.file_name();
                hashes
                    .extend(name.to_str().filter(|n| validate_hash(n).is_ok()).map(str::to_string));
            }
        }
        Ok(hashes)
    }

    /// `None` if the system does not tell.
    pub fn disk_space(&self) -> Option<DiskSpace> {
        let free_bytes = fs4::available_space(&self.root).ok()?;
        let total_bytes = fs4::total_space(&self.root).ok()?;
        (total_bytes > 0).then(|| DiskSpace {
            free_bytes,
            total_bytes,
            low: is_low(free_bytes, total_bytes),
        })
    }

    // ---- chunks -----------------------------------------------------------

    /// Where a chunk may be: as it came, and compressed.
    fn object_paths(&self, hash: &str) -> [PathBuf; 2] {
        CHUNK_DIRS.map(|dir| self.root.join(dir).join(&hash[..2]).join(hash))
    }

    pub fn has_chunk(&self, hash: &str) -> bool {
        validate_hash(hash).is_ok()
            && (self.is_staged(hash) || self.object_paths(hash).iter().any(|path| path.exists()))
    }

    fn is_staged(&self, hash: &str) -> bool {
        lock(&self.staged).chunks.contains_key(hash)
    }

    /// Notes a chunk that was written to `tmp/`. True once it is time to
    /// [`settle`](Self::settle).
    fn stage(&self, hash: &str, path: PathBuf, size: u64) -> bool {
        let mut staged = lock(&self.staged);
        if staged.chunks.contains_key(hash) {
            drop(staged);
            let _ = std::fs::remove_file(path);
            return false;
        }
        staged.chunks.insert(hash.to_string(), (path, size));
        staged.bytes += size;
        staged.chunks.len() >= STAGED_CHUNKS || staged.bytes >= STAGED_BYTES
    }

    /// Moves the staged chunks to their place once the disk has them.
    ///
    /// One that got lost is forgotten, so that a client sends it again, and does
    /// not get in the way of everybody else's.
    fn settle(&self) -> Result<()> {
        let _guard = lock(&self.settling);
        let batch: Vec<(String, PathBuf, u64, PathBuf)> = lock(&self.staged)
            .chunks
            .iter()
            .map(|(hash, (path, size))| {
                let [plain, packed] = self.object_paths(hash);
                let target = if is_packed(path) { packed } else { plain };
                (hash.clone(), path.clone(), *size, target)
            })
            .collect();
        if batch.is_empty() {
            return Ok(());
        }

        let mut shards = BTreeSet::new();
        for shard in batch.iter().filter_map(|(.., target)| target.parent()) {
            if shards.insert(shard.to_path_buf()) {
                std::fs::create_dir_all(shard)
                    .map_err(io(format!("could not create {}", shard.display())))?;
            }
        }

        at_once(&batch, |(hash, path, size, target)| {
            let failed = || io(format!("could not store {}", target.display()));
            let lost = match File::options().append(true).open(path) {
                Ok(file) => {
                    // The grace period starts now, not when it was staged.
                    let _ = file.set_modified(SystemTime::now());
                    // After a failure the system may have dropped the data, and
                    // would call a second attempt a success.
                    file.sync_all().err()
                }
                Err(error) if error.kind() == ErrorKind::NotFound => Some(error),
                Err(error) => return Err(failed()(error)),
            };
            if lost.is_none() {
                std::fs::rename(path, target).map_err(failed())?;
            }
            let mut staged = lock(&self.staged);
            staged.chunks.remove(hash);
            staged.bytes -= size;
            drop(staged);
            match lost {
                None => Ok(()),
                Some(error) => {
                    let _ = std::fs::remove_file(path);
                    if is_full(&error) {
                        return Err(failed()(error));
                    }
                    tracing::error!(chunk = hash, %error, "a chunk got lost before it was stored");
                    Ok(())
                }
            }
        })?;

        shards.extend(CHUNK_DIRS.map(|dir| self.root.join(dir)));
        at_once(&Vec::from_iter(shards), |shard| sync_dir(shard))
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
            if !self.is_staged(hash) && !self.refresh(hash) {
                missing.push(hash.clone());
            }
        }
        Ok(missing)
    }

    /// Restarts a chunk's grace period. False if the chunk is not there, or
    /// cannot be kept: having the client send it again is always safe.
    fn refresh(&self, hash: &str) -> bool {
        self.object_paths(hash).iter().any(|path| self.refresh_file(path))
    }

    fn refresh_file(&self, path: &Path) -> bool {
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
        if self.is_staged(hash) || self.refresh(hash) {
            return Ok(false);
        }
        let packed = pack(data, self.settings().compression);
        let kind = if packed.is_some() { PACKED } else { "chunk" };
        let data = packed.as_deref().unwrap_or(data);
        let counter = self.temp_counter.fetch_add(1, Ordering::Relaxed);
        let temp =
            self.root.join("tmp").join(format!("{hash}-{}-{counter}.{kind}", std::process::id()));
        std::fs::write(&temp, data).map_err(|source| {
            let _ = std::fs::remove_file(&temp);
            io(format!("could not write {}", temp.display()))(source)
        })?;
        if self.stage(hash, temp, data.len() as u64) {
            self.settle()?;
        }
        Ok(true)
    }

    /// Reads a chunk, and makes sure it is still what was stored.
    pub fn get_chunk(&self, hash: &str) -> Result<Vec<u8>> {
        validate_hash(hash).map_err(|e| StoreError::Invalid(e.to_string()))?;
        self.read_chunk(hash)?.or_else(|_| self.set_aside(hash))
    }

    /// A chunk's contents or, if they are damaged, the file that has them.
    fn read_chunk(&self, hash: &str) -> Result<std::result::Result<Vec<u8>, PathBuf>> {
        let staged = lock(&self.staged).chunks.get(hash).map(|(path, _)| path.clone());
        // One that is no longer staged has just moved.
        if let Some(path) = staged
            && let Ok(data) = std::fs::read(&path)
            && let Some(data) = contents(hash, data, is_packed(&path))
        {
            return Ok(Ok(data));
        }
        let mut damaged = None;
        for (path, packed) in self.object_paths(hash).into_iter().zip([false, true]) {
            match std::fs::read(&path) {
                Ok(data) => match contents(hash, data, packed) {
                    Some(data) => return Ok(Ok(data)),
                    None => damaged = Some(path),
                },
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(error) if is_media_error(&error) => {
                    tracing::error!(path = %path.display(), %error, "the disk cannot read a chunk");
                    damaged = Some(path);
                }
                Err(source) => {
                    return Err(io(format!("could not read {}", path.display()))(source));
                }
            }
        }
        damaged.map(Err).ok_or_else(|| StoreError::NotFound(format!("chunk {hash}")))
    }

    /// Moves a damaged chunk out of the way: while it is there, every backup
    /// takes it for a good one and does not send it again.
    fn set_aside(&self, hash: &str) -> Result<Vec<u8>> {
        let _guard = lock(&self.damage);
        let aside = self.root.join("damaged").join(hash);
        // There may be two copies, and one that is left would hide the damage.
        loop {
            let path = match self.read_chunk(hash) {
                // Somebody else may have done it, and a backup replaced it, meanwhile.
                Ok(Ok(data)) => return Ok(data),
                Ok(Err(path)) => path,
                Err(StoreError::NotFound(_)) => return Err(StoreError::Damaged(hash.to_string())),
                Err(error) => return Err(error),
            };
            std::fs::rename(&path, &aside)
                .map_err(io(format!("could not set {} aside", path.display())))?;
            self.changed.store(true, Ordering::Relaxed);
            tracing::error!(path = %aside.display(), "a chunk was damaged on disk, and set aside");
        }
    }

    /// Returns the subset of `hashes` that cannot be restored: those the store
    /// does not hold, and those whose contents are damaged.
    pub fn bad_chunks(&self, hashes: &[String]) -> Result<Vec<String>> {
        let mut bad = Vec::new();
        for hash in hashes {
            match self.get_chunk(hash) {
                Ok(_) => {}
                Err(StoreError::NotFound(_) | StoreError::Damaged(_)) => bad.push(hash.clone()),
                Err(error) => return Err(error),
            }
        }
        Ok(bad)
    }

    // ---- snapshots --------------------------------------------------------

    fn repo_dir(&self, repo: &str) -> Result<PathBuf> {
        validate_repo_name(repo).map_err(|e| StoreError::Invalid(e.to_string()))?;
        Ok(self.root.join("repos").join(repo))
    }

    /// Stores a manifest, assigning it a fresh id, unless it is one that was
    /// stored already and whose sender did not get to hear about it.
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
        self.settle()?;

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
        sync_dir(&dir)?;
        sync_dir(&self.root.join("repos"))?;

        let _storing = lock(&self.storing);
        if let Some(summary) = self.find_resent(&dir, &snapshot)? {
            tracing::info!(repo, snapshot = summary.id, "a snapshot was sent again");
            return Ok(summary);
        }
        snapshot.id = new_snapshot_id();
        while dir.join("snapshots").join(format!("{}.json", snapshot.id)).exists() {
            snapshot.id = new_snapshot_id();
        }

        let summary = snapshot.summary();
        // The manifest lands first: an index entry without a manifest would
        // show a snapshot that cannot be restored.
        self.write_atomically(
            &dir.join("snapshots").join(format!("{}.json", snapshot.id)),
            &seal(serde_json::to_vec(&snapshot).map_err(|source| StoreError::Corrupt {
                path: "the manifest being stored".into(),
                source,
            })?),
        )?;
        self.write_atomically(
            &dir.join("index").join(format!("{}.json", summary.id)),
            &serde_json::to_vec(&summary).map_err(|source| StoreError::Corrupt {
                path: "the summary being stored".into(),
                source,
            })?,
        )?;

        self.history.change(today(), |day| day.add_backup(&summary));
        self.changed.store(true, Ordering::Relaxed);
        Ok(summary)
    }

    /// A recent snapshot that is the same as this one. The time in it is exact
    /// enough to tell two backups of the same files apart.
    fn find_resent(&self, dir: &Path, new: &Snapshot) -> Result<Option<SnapshotSummary>> {
        let since = jiff::Timestamp::now() - RESENT_WITHIN;
        for id in self.snapshot_ids(dir)? {
            if crate::retention::time_of(&id).is_none_or(|time| time < since) {
                continue;
            }
            let index = std::fs::read(dir.join("index").join(format!("{id}.json"))).ok();
            let Some(summary) =
                index.and_then(|json| serde_json::from_slice::<SnapshotSummary>(&json).ok())
            else {
                continue;
            };
            if summary.created_at == new.created_at
                && let Ok(old) = read_manifest(&dir.join("snapshots").join(format!("{id}.json")))
                && old == (Snapshot { id, ..new.clone() })
            {
                return Ok(Some(summary));
            }
        }
        Ok(None)
    }

    pub fn get_snapshot(&self, repo: &str, id: &str) -> Result<Snapshot> {
        read_manifest(&self.snapshot_path(repo, id)?)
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
        // It is no longer a problem, and measuring again may take a while.
        if let Some(damaged) = &mut *lock(&self.damaged)
            && damaged.iter().any(|s| s.repo == repo && s.id == id)
        {
            Arc::make_mut(damaged).retain(|s| s.repo != repo || s.id != id);
        }
        self.changed.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Summaries for one repository, newest first.
    pub fn list_snapshots(&self, repo: &str) -> Result<Vec<SnapshotSummary>> {
        let dir = self.repo_dir(repo)?;
        let index = dir.join("index");
        if !index.exists() {
            if !dir.exists() {
                return Err(StoreError::NotFound(format!("repository {repo}")));
            }
            // Gone, and the snapshots are not. Without it they all get listed too.
            if let Err(error) = std::fs::create_dir_all(&index) {
                tracing::warn!(path = %index.display(), %error, "could not create the index");
            }
        }

        let mut summaries = Vec::new();
        for id in self.snapshot_ids(&dir)? {
            let path = index.join(format!("{id}.json"));
            let indexed = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
            match indexed.map_or_else(|| self.index_again(repo, &id, &path), Ok) {
                Ok(summary) => summaries.push(summary),
                // Deleted since it was listed.
                Err(StoreError::NotFound(_)) => {}
                Err(error) => tracing::error!(%error, "a snapshot cannot be read"),
            }
        }
        sort_newest_first(&mut summaries);
        Ok(summaries)
    }

    /// The index only saves reading manifests; what it lost comes from those.
    fn index_again(&self, repo: &str, id: &str, path: &Path) -> Result<SnapshotSummary> {
        let summary = self.get_snapshot(repo, id)?.summary();
        tracing::warn!(path = %path.display(), "a snapshot was not in the index; adding it");
        let json = serde_json::to_vec(&summary).unwrap_or_default();
        if let Err(error) = self.write_atomically(path, &json) {
            tracing::warn!(%error, "could not add it");
        }
        Ok(summary)
    }

    /// The ids of a repository's snapshots, by their manifests. An error, and not
    /// a shorter list, if some cannot be seen: cleanup goes by it.
    fn snapshot_ids(&self, repo_dir: &Path) -> Result<Vec<String>> {
        let dir = repo_dir.join("snapshots");
        let failed = || io(format!("could not list {}", dir.display()));
        let entries = match std::fs::read_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries.map_err(failed())?,
        };
        let mut ids = Vec::new();
        for entry in entries {
            let name = entry.map_err(failed())?.file_name();
            ids.extend(name.to_str().and_then(|n| n.strip_suffix(".json")).map(str::to_string));
        }
        Ok(ids)
    }

    /// When a repository last got a snapshot. By the server's clock, as a machine
    /// whose own is wrong could look fine for ever.
    pub fn last_backup(&self, repo: &str) -> Result<Option<jiff::Timestamp>> {
        let ids = self.snapshot_ids(&self.repo_dir(repo)?)?;
        Ok(ids.iter().filter_map(|id| crate::retention::time_of(id)).max())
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
        let mut names: Vec<String> = self
            .repo_dirs()?
            .iter()
            .filter_map(|dir| dir.file_name()?.to_str())
            .filter(|name| validate_repo_name(name).is_ok())
            .map(str::to_string)
            .collect();
        names.sort();
        Ok(names)
    }

    /// All directories in `repos/`, also those somebody gave another name.
    fn repo_dirs(&self) -> Result<Vec<PathBuf>> {
        let repos = self.root.join("repos");
        let mut dirs = Vec::new();
        let entries =
            std::fs::read_dir(&repos).map_err(io(format!("could not list {}", repos.display())))?;
        for entry in entries {
            let failed = || io(format!("could not list {}", repos.display()));
            let entry = entry.map_err(failed())?;
            if std::fs::metadata(entry.path()).map_err(failed())?.is_dir() {
                dirs.push(entry.path());
            }
        }
        Ok(dirs)
    }

    /// Whether anything was ever stored in a repository.
    pub fn has_repo(&self, repo: &str) -> Result<bool> {
        let dir = self.repo_dir(repo)?;
        dir.try_exists().map_err(io(format!("could not look for {}", dir.display())))
    }

    pub fn repos(&self) -> Result<Vec<RepoInfo>> {
        let rules = self.retention().unwrap_or_else(|error| {
            tracing::error!(%error, "keeping every snapshot");
            RetentionRules::default()
        });
        let mut repos = Vec::new();
        for name in self.repo_names()? {
            let snapshots = self.list_snapshots(&name)?;
            repos.push(RepoInfo {
                // Known to the credentials, not to the storage.
                owner: None,
                latest_snapshot: snapshots.first().map(|s| s.created_at.clone()),
                snapshots: snapshots.len() as u64,
                retention: rules.for_repo(&name),
                name,
            });
        }
        Ok(repos)
    }

    fn retention_path(&self) -> PathBuf {
        self.root.join("retention.json")
    }

    /// Fails if the rules cannot be read, rather than falling back to others.
    pub fn retention(&self) -> Result<RetentionRules> {
        let path = self.retention_path();
        match std::fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json)
                .map_err(|source| StoreError::Corrupt { path: path.display().to_string(), source }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RetentionRules::default()),
            Err(source) => Err(io(format!("could not read {}", path.display()))(source)),
        }
    }

    pub fn set_retention(&self, rules: &RetentionRules) -> Result<()> {
        check_retention(rules)?;
        let path = self.retention_path();
        let json = serde_json::to_vec_pretty(rules)
            .map_err(|source| StoreError::Corrupt { path: path.display().to_string(), source })?;
        self.write_atomically(&path, &json)
    }

    /// The snapshots that `rules` would delete now, as repository and id, and how
    /// many there are in all.
    pub fn due(&self, rules: &RetentionRules) -> Result<(Vec<(String, String)>, u64)> {
        check_retention(rules)?;
        let (now, zone) = (jiff::Timestamp::now(), jiff::tz::TimeZone::system());
        let (mut due, mut total) = (Vec::new(), 0);
        for repo in self.repo_names()? {
            let mut snapshots = self.list_snapshots(&repo)?;
            total += snapshots.len() as u64;
            if let Some(keep) = rules.for_repo(&repo) {
                snapshots.iter_mut().for_each(|snapshot| self.name_only_file(snapshot));
                let ids = crate::retention::due(&snapshots, keep, now, &zone);
                due.extend(ids.into_iter().map(|id| (repo.clone(), id)));
            }
        }
        Ok((due, total))
    }

    /// Before 0.1.4, a snapshot of one file did not say so, and looked like one
    /// of the directory that the file is in. Backups of another file from there
    /// must not count as newer ones of this.
    fn name_only_file(&self, snapshot: &mut SnapshotSummary) {
        let stats = &snapshot.stats;
        if snapshot.file.is_some() || (stats.files, stats.dirs, stats.symlinks) != (1, 0, 0) {
            return;
        }
        let manifest = self.get_snapshot(&snapshot.repo, &snapshot.id).ok();
        let name = manifest.and_then(|manifest| Some(manifest.entries.first()?.path.clone()));
        // If that cannot be told, it is like no other, and stays.
        snapshot.file = Some(name.unwrap_or_else(|| format!("/{}", snapshot.id)));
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
    /// Chunks younger than [`GC_GRACE`] are spared, so that a backup still in
    /// flight keeps the chunks it is counting on. Looking for the others can
    /// take long, and nobody has to wait for that. Only removing them takes the
    /// write side of the store lock, a batch at a time and after another look at
    /// what has changed.
    pub fn collect_garbage(&self) -> Result<GcReport> {
        let _collecting = lock(&self.collecting);
        let mut references = References::default();
        self.note_references(&mut references)?;

        let cutoff = SystemTime::now() - GC_GRACE;
        let mut report = GcReport::default();
        let mut doomed: Vec<(PathBuf, u64)> = Vec::new();

        self.walk_objects(|path: &Path, metadata: &std::fs::Metadata, _: &mut ()| {
            let name = match path.file_name().and_then(|n| n.to_str()) {
                Some(name) => name,
                None => return,
            };
            if references.chunks.contains(name) {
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

        for batch in doomed.chunks(GC_BATCH) {
            let _guard = self.gc_lock.write().unwrap_or_else(|e| e.into_inner());
            self.note_references(&mut references)?;
            for (path, size) in batch {
                let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
                let modified = std::fs::metadata(path).and_then(|metadata| metadata.modified());
                if references.chunks.contains(name) || modified.is_ok_and(|time| time > cutoff) {
                    report.kept_objects += 1;
                    continue;
                }
                match std::fs::remove_file(path) {
                    Ok(()) => {
                        report.removed_objects += 1;
                        report.freed_bytes += size;
                    }
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "could not remove a chunk");
                        report.kept_objects += 1;
                    }
                }
            }
        }
        if report.removed_objects > 0 {
            self.changed.store(true, Ordering::Relaxed);
        }
        Ok(report)
    }

    /// Adds the chunks of all snapshots that have not been read yet.
    ///
    /// By the manifests, not the index, and in every directory, whatever its
    /// name: a chunk that is missing here gets deleted.
    fn note_references(&self, references: &mut References) -> Result<()> {
        for dir in self.repo_dirs()? {
            for id in self.snapshot_ids(&dir)? {
                let path = dir.join("snapshots").join(format!("{id}.json"));
                if references.read.contains(&path) {
                    continue;
                }
                match read_manifest(&path) {
                    Ok(snapshot) => {
                        references.chunks.extend(snapshot.chunk_hashes().map(str::to_string));
                    }
                    // Deleted since it was listed.
                    Err(StoreError::NotFound(_)) => continue,
                    Err(error) => return Err(error),
                }
                references.read.insert(path);
            }
        }
        Ok(())
    }

    fn walk_objects<T: Default>(
        &self,
        mut visit: impl FnMut(&Path, &std::fs::Metadata, &mut T),
    ) -> Result<T> {
        let mut accumulator = T::default();
        let mut shards = Vec::new();
        for dir in CHUNK_DIRS.map(|dir| self.root.join(dir)) {
            let entries =
                std::fs::read_dir(&dir).map_err(io(format!("could not list {}", dir.display())))?;
            shards.extend(entries.flatten());
        }
        for shard in shards {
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

    /// Writes through a staging file so readers never observe a partial file,
    /// not even after a power cut.
    fn write_atomically(&self, path: &Path, data: &[u8]) -> Result<()> {
        let counter = self.temp_counter.fetch_add(1, Ordering::Relaxed);
        let temp = self.root.join("tmp").join(format!("{}-{counter}.part", std::process::id()));
        let written = File::create(&temp).and_then(|mut file| {
            std::io::Write::write_all(&mut file, data)?;
            file.sync_all()
        });
        written.and_then(|()| std::fs::rename(&temp, path)).map_err(|source| {
            let _ = std::fs::remove_file(&temp);
            io(format!("could not write {}", path.display()))(source)
        })?;
        path.parent().map_or(Ok(()), sync_dir)
    }
}

/// What a cleanup has to keep.
#[derive(Default)]
struct References {
    chunks: HashSet<String>,
    /// The manifests that these are from.
    read: HashSet<PathBuf>,
}

fn read_manifest(path: &Path) -> Result<Snapshot> {
    let id = || path.file_stem().unwrap_or_default().display().to_string();
    let damaged = |reason: String| StoreError::DamagedList { id: id(), reason };
    let bytes = std::fs::read(path).map_err(|source| match source.kind() {
        ErrorKind::NotFound => StoreError::NotFound(format!("snapshot {}", id())),
        _ if is_media_error(&source) => damaged(source.to_string()),
        _ => io(format!("could not read {}", path.display()))(source),
    })?;
    if !is_unchanged(&bytes) {
        return Err(damaged("it is not what was stored".into()));
    }
    serde_json::from_slice(&bytes).map_err(|error| damaged(error.to_string()))
}

/// How the last field of a manifest begins: the hash of all that is before it.
const CHECKSUM: &[u8] = b",\"checksum\":\"";
/// How long that field is, with the end of the manifest.
const CHECKSUM_LEN: usize = CHECKSUM.len() + 64 + 2;

/// Adds a checksum to a manifest, by which damage shows that leaves it readable,
/// such as another letter in a name. Versions before 0.1.6 ignore it.
fn seal(mut manifest: Vec<u8>) -> Vec<u8> {
    debug_assert_eq!(manifest.last(), Some(&b'}'));
    manifest.pop();
    let hash = blake3::hash(&manifest).to_hex();
    manifest.extend_from_slice(CHECKSUM);
    manifest.extend_from_slice(hash.as_bytes());
    manifest.extend_from_slice(b"\"}");
    manifest
}

/// Whether a manifest still matches its checksum. Those from before 0.1.6 have
/// none. No other field can look like one: quotes in a text are escaped.
fn is_unchanged(manifest: &[u8]) -> bool {
    let start = manifest.len().saturating_sub(CHECKSUM_LEN);
    let (contents, end) = manifest.split_at(start);
    end.strip_prefix(CHECKSUM).is_none_or(|hash| {
        hash.strip_suffix(b"\"}") == Some(blake3::hash(contents).to_hex().as_bytes())
    })
}

fn damaged_snapshot(
    repo: &str,
    id: String,
    files: Option<u64>,
    example: Option<String>,
) -> DamagedSnapshot {
    let created_at = crate::retention::time_of(&id).map(|time| time.to_string());
    DamagedSnapshot { repo: repo.to_string(), id, created_at, files, example }
}

fn is_low(free: u64, total: u64) -> bool {
    free < (total / 10).min(LOW_SPACE)
}

fn check_path(root: &Path) -> PathBuf {
    root.join("check.json")
}

/// How far the check of stored data was. If that is lost, it starts over.
fn read_check(root: &Path) -> Progress {
    let json = std::fs::read(check_path(root)).unwrap_or_default();
    serde_json::from_slice(&json).unwrap_or_default()
}

/// A chunk's address, in a quarter of the memory.
fn to_bytes(hash: &str) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(hash, &mut bytes).is_ok().then_some(bytes)
}

/// The extension that compressed chunks have in `tmp/`.
const PACKED: &str = "zst";

fn is_packed(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == PACKED)
}

/// Compresses a chunk, unless that saves too little to be worth undoing at each
/// restore, as with photos, videos and archives.
fn pack(data: &[u8], compression: Compression) -> Option<Vec<u8>> {
    let packed = zstd::bulk::compress(data, level(compression)).ok()?;
    (packed.len() < data.len() - data.len() / 16).then_some(packed)
}

/// What is in a chunk's file, if it is still what was stored.
fn contents(hash: &str, data: Vec<u8>, packed: bool) -> Option<Vec<u8>> {
    let data = if packed { zstd::decode_all(data.as_slice()).ok()? } else { data };
    (blake3::hash(&data).to_hex().as_str() == hash).then_some(data)
}

fn check_retention(rules: &RetentionRules) -> Result<()> {
    for repo in rules.repos.keys() {
        validate_repo_name(repo).map_err(|e| StoreError::Invalid(e.to_string()))?;
    }
    for keep in rules.repos.values().chain([&rules.default]).flatten() {
        let counts = [keep.daily, keep.weekly, keep.monthly];
        if counts.iter().all(|count| *count == 0) {
            return Err(StoreError::Invalid("keep at least one backup".into()));
        }
        if counts.iter().any(|count| *count > MAX_KEPT) {
            return Err(StoreError::Invalid(format!(
                "keep at most {MAX_KEPT} days, weeks or months, or everything"
            )));
        }
    }
    Ok(())
}

/// Runs `work` for each item, several at a time. All are tried, whatever fails.
fn at_once<T: Sync>(items: &[T], work: impl Fn(&T) -> Result<()> + Sync) -> Result<()> {
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..SYNC_THREADS.min(items.len()) {
            scope.spawn(|| {
                while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(error) = work(item) {
                        *lock(&failure) = Some(error);
                    }
                }
            });
        }
    });
    failure.into_inner().unwrap_or_else(PoisonError::into_inner).map_or(Ok(()), Err)
}

/// Waits until the disk has a directory's entries, as after a rename. Windows
/// has no such thing: its file systems see to it themselves.
fn sync_dir(path: &Path) -> Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(io(format!("could not write {} to disk", path.display())))
}

/// Orders snapshots by when they were stored, newest first.
///
/// That is in the id, by the server's clock. A machine whose own clock was once
/// ahead would otherwise have that one backup as its latest for years. Ids only
/// go to the second, so within one the machine's time decides. Snapshots without
/// any readable time sort last rather than disappearing from the listing.
fn sort_newest_first(summaries: &mut [SnapshotSummary]) {
    summaries.sort_by_cached_key(|summary| {
        let taken = summary.created_at.parse::<jiff::Timestamp>().ok();
        (
            std::cmp::Reverse(crate::retention::time_of(&summary.id).or(taken)),
            std::cmp::Reverse(taken),
            std::cmp::Reverse(summary.id.clone()),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use easybackup_core::manifest::{Entry, EntryKind, PROTOCOL_VERSION, Stats};
    use easybackup_core::protocol::Retention;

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
            file: None,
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
    fn storage_is_measured_for_each_repository() {
        let (_dir, store) = store();
        let put = |data: &[u8]| {
            let hash = blake3::hash(data).to_hex().to_string();
            store.put_chunk(&hash, data).unwrap();
            hash
        };
        // Too short to be compressed.
        let (shared, own, unused) = (put(b"shared"), put(b"own"), put(b"unused"));
        assert!(store.has_chunk(&unused));
        store.create_snapshot("laptop", snapshot("laptop", vec![shared.clone(), own])).unwrap();
        for _ in 0..2 {
            let again = vec![shared.clone(), shared.clone()];
            store.create_snapshot("desktop", snapshot("desktop", again)).unwrap();
        }
        assert!(store.has_changed());
        store.measure().unwrap();
        assert!(!store.has_changed());

        let day = store.history().day(today());
        assert_eq!(day.used_bytes, Some(6 + 3 + 6));
        // Each file claims to have 3 bytes.
        let size = |repo: &str| (day.repos[repo].used_bytes, day.repos[repo].backup_bytes);
        assert_eq!(size("laptop"), (Some(9), Some(3)));
        assert_eq!(size("desktop"), (Some(6), Some(6)), "chunks count once in a repository");
    }

    #[test]
    fn a_changed_list_of_files_is_noticed() {
        let (_dir, store) = store();
        let summary = store.create_snapshot("laptop", snapshot("laptop", vec![])).unwrap();
        let path = store.snapshot_path("laptop", &summary.id).unwrap();
        let good = std::fs::read(&path).unwrap();
        assert_eq!(store.get_snapshot("laptop", &summary.id).unwrap().entries.len(), 1);

        // Still a manifest, but of another file.
        let text = String::from_utf8(good.clone()).unwrap();
        std::fs::write(&path, text.replace("file.bin", "file.bim")).unwrap();
        let read = store.get_snapshot("laptop", &summary.id);
        assert!(matches!(read, Err(StoreError::DamagedList { .. })), "{read:?}");
        store.measure().unwrap();
        let damaged = store.damaged_snapshots().unwrap();
        assert_eq!((damaged[0].id.as_str(), damaged[0].files), (summary.id.as_str(), None));
        store.delete_snapshot("laptop", &summary.id).unwrap();
        assert!(store.damaged_snapshots().unwrap().is_empty(), "gone without measuring again");

        // Any other byte counts too, except in the name of the checksum.
        let name = good.len() - CHECKSUM_LEN..good.len() - CHECKSUM_LEN + CHECKSUM.len();
        for at in (0..good.len()).filter(|at| !name.contains(at)) {
            let mut bad = good.clone();
            bad[at] ^= 1;
            std::fs::write(&path, &bad).unwrap();
            assert!(store.get_snapshot("laptop", &summary.id).is_err(), "byte {at}");
        }

        // One from before there were checksums.
        let start = good.len() - CHECKSUM_LEN;
        std::fs::write(&path, [&good[..start], b"}"].concat()).unwrap();
        assert_eq!(store.get_snapshot("laptop", &summary.id).unwrap().id, summary.id);
    }

    #[test]
    fn damaged_snapshots_are_named_until_a_backup_repairs_them() {
        let (_dir, store) = store();
        let hash = stored(&store, b"a photo");
        let whole = store.create_snapshot("desktop", snapshot("desktop", vec![])).unwrap();
        assert!(store.damaged_snapshots().is_none(), "nobody has looked yet");
        store.measure().unwrap();
        assert!(store.damaged_snapshots().unwrap().is_empty());

        std::fs::write(plain_path(&store, &hash), b"a phot0").unwrap();
        while crate::check::step(&store, jiff::Timestamp::now(), |_| {}).is_zero() {}
        assert!(store.has_changed(), "so that it is measured again");
        store.measure().unwrap();
        let damaged = store.damaged_snapshots().unwrap();
        assert_eq!(damaged.len(), 1);
        assert_eq!(damaged[0].repo, "laptop");
        assert_ne!(damaged[0].id, whole.id);
        assert_eq!((damaged[0].files, damaged[0].example.as_deref()), (Some(1), Some("file.bin")));

        // Chunks count as soon as they are here, staged or not.
        store.put_chunk(&hash, b"a photo").unwrap();
        store.measure().unwrap();
        assert!(store.damaged_snapshots().unwrap().is_empty());
    }

    #[test]
    fn space_runs_low_before_it_runs_out() {
        let gib = 1024 * 1024 * 1024;
        assert!(is_low(9 * gib, 100 * gib) && !is_low(11 * gib, 100 * gib));
        assert!(is_low(99 * gib, 10_000 * gib) && !is_low(101 * gib, 10_000 * gib));
        let (_dir, store) = store();
        let space = store.disk_space().unwrap();
        assert!(space.free_bytes <= space.total_bytes);
    }

    #[test]
    fn deleted_snapshots_stay_in_the_history() {
        let (dir, store) = store();
        let first = store.create_snapshot("laptop", snapshot("laptop", vec![])).unwrap();
        store.create_snapshot("laptop", snapshot("laptop", vec![])).unwrap();
        store.delete_snapshot("laptop", &first.id).unwrap();
        let backups = |store: &Store| store.history().day(today()).repos["laptop"].backups;
        assert_eq!(backups(&store), 2);
        drop(store);
        assert_eq!(backups(&Store::open(dir.path()).unwrap()), 2);

        // A server from before there was a history starts with what it has.
        std::fs::remove_dir_all(dir.path().join("history")).unwrap();
        assert_eq!(backups(&Store::open(dir.path()).unwrap()), 1);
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
        // The machine's clock was ahead when it made the older one.
        let mut older = snapshot("laptop", vec![]);
        older.created_at = "2036-01-01T00:00:00Z".into();
        let mut newer = snapshot("laptop", vec![]);
        newer.created_at = "2026-06-01T12:00:00Z".into();

        let newer = store.create_snapshot("laptop", newer).unwrap().id;
        let older = store.create_snapshot("laptop", older).unwrap();
        let older = backdate(&store, &older, 3);

        let listed = store.list_snapshots("laptop").unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, newer);
        assert_eq!(listed[1].id, older);
        assert_eq!(store.get_snapshot("laptop", &older).unwrap().id, older);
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
        second.tags = vec!["another one".into()];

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
        filetime::set_file_mtime(plain_path(&store, &orphan_hash), old).unwrap();
        filetime::set_file_mtime(plain_path(&store, &referenced_hash), old).unwrap();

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
        store.settle().unwrap();
        let old = filetime::FileTime::from_system_time(SystemTime::now() - GC_GRACE * 2);
        filetime::set_file_mtime(plain_path(&store, &hash), old).unwrap();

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

    /// Where a chunk is that is too short to compress.
    fn plain_path(store: &Store, hash: &str) -> PathBuf {
        store.object_paths(hash)[0].clone()
    }

    fn stored(store: &Store, data: &[u8]) -> String {
        let hash = blake3::hash(data).to_hex().to_string();
        store.put_chunk(&hash, data).unwrap();
        store.create_snapshot("laptop", snapshot("laptop", vec![hash.clone()])).unwrap();
        hash
    }

    #[test]
    fn a_damaged_chunk_is_found_and_the_next_backup_replaces_it() {
        let (_dir, store) = store();
        let hash = stored(&store, b"precious");
        let hashes = std::slice::from_ref(&hash);
        assert!(store.bad_chunks(hashes).unwrap().is_empty());

        std::fs::write(plain_path(&store, &hash), b"").unwrap();
        assert_eq!(store.bad_chunks(hashes).unwrap(), hashes);
        assert_eq!(store.missing_chunks(hashes).unwrap(), hashes, "so the client sends it");
        assert!(store.put_chunk(&hash, b"precious").unwrap());
        assert_eq!(store.get_chunk(&hash).unwrap(), b"precious");

        store.settle().unwrap();
        std::fs::write(plain_path(&store, &hash), b"rotten").unwrap();
        assert!(matches!(store.get_chunk(&hash), Err(StoreError::Damaged(_))));
        assert!(matches!(store.get_chunk(&hash), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn a_lost_index_costs_nothing() {
        let (_dir, store) = store();
        let hash = stored(&store, b"still needed");
        let before = store.list_snapshots("laptop").unwrap();
        let entry = store.root().join("repos/laptop/index").join(format!("{}.json", before[0].id));
        let old = filetime::FileTime::from_system_time(SystemTime::now() - GC_GRACE * 2);
        filetime::set_file_mtime(plain_path(&store, &hash), old).unwrap();

        std::fs::remove_file(&entry).unwrap();
        assert_eq!(store.collect_garbage().unwrap().removed_objects, 0);
        assert_eq!(store.list_snapshots("laptop").unwrap(), before);
        assert!(entry.exists(), "it is put back");
        std::fs::write(&entry, b"{").unwrap();
        assert_eq!(store.list_snapshots("laptop").unwrap(), before);
    }

    #[test]
    fn snapshots_without_any_index_are_still_listed() {
        let (_dir, store) = store();
        stored(&store, b"abc");
        let before = store.list_snapshots("laptop").unwrap();
        let index = store.root().join("repos/laptop/index");
        std::fs::remove_dir_all(&index).unwrap();
        assert_eq!(store.list_snapshots("laptop").unwrap(), before);
        assert_eq!(std::fs::read_dir(&index).unwrap().count(), 1, "and it is made again");
        assert!(matches!(store.list_snapshots("other"), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn a_snapshot_that_is_sent_again_is_stored_once() {
        let (_dir, store) = store();
        let sent = snapshot("laptop", vec![]);
        let first = store.create_snapshot("laptop", sent.clone()).unwrap();
        assert_eq!(store.create_snapshot("laptop", sent.clone()).unwrap(), first);
        assert_eq!(store.list_snapshots("laptop").unwrap().len(), 1);

        let next = Snapshot { created_at: easybackup_core::util::now_rfc3339(), ..sent };
        assert_ne!(store.create_snapshot("laptop", next).unwrap().id, first.id);
    }

    #[test]
    fn a_chunk_that_got_lost_does_not_stop_other_backups() {
        let (_dir, store) = store();
        let lost = blake3::hash(b"lost").to_hex().to_string();
        store.put_chunk(&lost, b"lost").unwrap();
        for entry in std::fs::read_dir(store.root().join("tmp")).unwrap().flatten() {
            std::fs::remove_file(entry.path()).unwrap();
        }
        stored(&store, b"somebody else's");

        let wanted = snapshot("laptop", vec![lost.clone()]);
        let refused = store.create_snapshot("laptop", wanted.clone());
        assert!(matches!(refused, Err(StoreError::MissingChunks(1))), "{refused:?}");
        assert!(store.put_chunk(&lost, b"lost").unwrap(), "it can be sent again");
        store.create_snapshot("laptop", wanted).unwrap();
    }

    #[test]
    fn only_one_server_uses_a_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("new/data");
        let held = claim(&data).unwrap();
        assert!(held.is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&data).unwrap().permissions().mode() & 0o777, 0o700);
        }
        assert!(matches!(claim(&data), Err(StoreError::Invalid(_))));
        drop(held);
        assert!(claim(&data).unwrap().is_some());
    }

    #[test]
    fn a_renamed_repository_keeps_its_chunks() {
        let (_dir, store) = store();
        let hash = stored(&store, b"abc");
        let repos = store.root().join("repos");
        std::fs::rename(repos.join("laptop"), repos.join("laptop (old)")).unwrap();
        let old = filetime::FileTime::from_system_time(SystemTime::now() - GC_GRACE * 2);
        filetime::set_file_mtime(plain_path(&store, &hash), old).unwrap();
        assert_eq!(store.collect_garbage().unwrap().removed_objects, 0);
        assert!(store.repos().unwrap().is_empty());
    }

    #[test]
    fn files_from_one_directory_do_not_push_each_other_out() {
        let (_dir, store) = store();
        let hash = blake3::hash(b"abc").to_hex().to_string();
        store.put_chunk(&hash, b"abc").unwrap();
        for (days, file, says_so) in
            [(9, "a.db", false), (8, "b.db", false), (7, "a.db", true), (6, "b.db", true)]
        {
            let mut one = snapshot("laptop", vec![hash.clone()]);
            one.entries[0].path = file.into();
            one.stats.files = 1;
            one.file = says_so.then(|| file.into());
            let made = store.create_snapshot("laptop", one).unwrap();
            backdate(&store, &made, days);
        }
        let keep = Retention { daily: 1, weekly: 0, monthly: 0 };
        let rules = RetentionRules { default: Some(keep), ..RetentionRules::default() };
        let (due, _) = store.due(&rules).unwrap();
        let mut files: Vec<String> = due
            .iter()
            .map(|(repo, id)| store.get_snapshot(repo, id).unwrap().entries[0].path.clone())
            .collect();
        files.sort();
        assert_eq!(files, ["a.db", "b.db"], "the older one of each");
    }

    #[test]
    fn cleanup_deletes_nothing_when_a_manifest_cannot_be_read() {
        let (_dir, store) = store();
        let hash = stored(&store, b"whose am I?");
        let id = store.list_snapshots("laptop").unwrap()[0].id.clone();
        let old = filetime::FileTime::from_system_time(SystemTime::now() - GC_GRACE * 2);
        filetime::set_file_mtime(plain_path(&store, &hash), old).unwrap();
        std::fs::write(store.snapshot_path("laptop", &id).unwrap(), b"{").unwrap();
        assert!(matches!(store.collect_garbage(), Err(StoreError::DamagedList { .. })));
        assert!(store.has_chunk(&hash));
    }

    #[test]
    fn chunks_sent_before_a_restart_are_still_there_after_it() {
        let (dir, store) = store();
        let hash = blake3::hash(b"sent").to_hex().to_string();
        store.put_chunk(&hash, b"sent").unwrap();
        assert!(!plain_path(&store, &hash).exists(), "not before the disk has it");
        assert_eq!(store.get_chunk(&hash).unwrap(), b"sent");
        // Cut off by the power, so that only a part of it was written.
        let cut = blake3::hash(b"cut off").to_hex().to_string();
        std::fs::write(store.root().join("tmp").join(format!("{cut}-1-1.chunk")), b"cut").unwrap();
        drop(store);

        let store = Store::open(dir.path()).unwrap();
        assert!(plain_path(&store, &hash).exists());
        assert!(!store.has_chunk(&cut));
        assert_eq!(std::fs::read_dir(store.root().join("tmp")).unwrap().count(), 0);
        store.create_snapshot("laptop", snapshot("laptop", vec![hash])).unwrap();
    }

    #[test]
    fn many_chunks_do_not_wait_for_a_snapshot() {
        let (_dir, store) = store();
        for n in 0..STAGED_CHUNKS {
            let data = n.to_string();
            store
                .put_chunk(blake3::hash(data.as_bytes()).to_hex().as_str(), data.as_bytes())
                .unwrap();
        }
        assert_eq!(store.stats().unwrap().objects, STAGED_CHUNKS as u64);
        assert!(lock(&store.staged).chunks.is_empty());
        assert_eq!(lock(&store.staged).bytes, 0);
    }

    /// Gives a snapshot the id it would have had some days ago.
    fn backdate(store: &Store, summary: &SnapshotSummary, days: i64) -> String {
        let time = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days);
        let id = format!("{}-{}", time.strftime("%Y%m%dT%H%M%SZ"), &summary.id[17..]);
        let mut manifest = store.get_snapshot(&summary.repo, &summary.id).unwrap();
        manifest.id = id.clone();
        store.delete_snapshot(&summary.repo, &summary.id).unwrap();
        let path = store.root().join("repos").join(&summary.repo).join("snapshots");
        std::fs::write(path.join(format!("{id}.json")), serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        id
    }

    #[test]
    fn old_snapshots_are_deleted_only_where_the_rules_say_so() {
        let (_dir, store) = store();
        let hash = blake3::hash(b"abc").to_hex().to_string();
        store.put_chunk(&hash, b"abc").unwrap();
        for repo in ["laptop", "archive"] {
            for days in [0, 100, 200] {
                let made = store.create_snapshot(repo, snapshot(repo, vec![hash.clone()])).unwrap();
                backdate(&store, &made, days);
            }
        }
        let count = |repo: &str| store.list_snapshots(repo).unwrap().len();

        crate::retention::clean_up(&store).unwrap();
        assert_eq!((count("laptop"), count("archive")), (3, 3), "nothing without rules");

        let keep = Some(Retention { daily: 1, weekly: 0, monthly: 0 });
        let rules = RetentionRules { default: keep, repos: [("archive".into(), None)].into() };
        store.set_retention(&rules).unwrap();
        assert_eq!(store.due(&rules).unwrap().0.len(), 2);
        assert_eq!(count("laptop"), 3, "saving deletes nothing yet");

        crate::retention::clean_up(&store).unwrap();
        assert_eq!((count("laptop"), count("archive")), (1, 3));
        crate::retention::clean_up(&store).unwrap();
        assert_eq!((count("laptop"), count("archive")), (1, 3));
        assert!(store.has_chunk(&hash));
    }

    #[test]
    fn rules_that_cannot_be_read_delete_nothing() {
        let (dir, store) = store();
        let hash = blake3::hash(b"abc").to_hex().to_string();
        store.put_chunk(&hash, b"abc").unwrap();
        for days in [100, 200] {
            let made =
                store.create_snapshot("laptop", snapshot("laptop", vec![hash.clone()])).unwrap();
            backdate(&store, &made, days);
        }
        std::fs::write(dir.path().join("retention.json"), r#"{"default":{"daily":1}}"#).unwrap();
        assert!(crate::retention::clean_up(&store).is_err());
        assert_eq!(store.list_snapshots("laptop").unwrap().len(), 2);
        assert_eq!(store.repos().unwrap().len(), 1);
    }

    #[test]
    fn chunks_are_compressed_when_that_saves_space() {
        let (dir, store) = store();
        let text = b"the same line of a log, over and over\n".repeat(20_000);
        // Hashes look random, so nothing can be made of them.
        let noise: Vec<u8> =
            (0..4000u32).flat_map(|n| *blake3::hash(&n.to_le_bytes()).as_bytes()).collect();
        let (text_hash, noise_hash) = (stored(&store, &text), stored(&store, &noise));

        let [_, packed] = store.object_paths(&text_hash);
        assert!(packed.metadata().unwrap().len() < text.len() as u64 / 100);
        assert_eq!(std::fs::read(plain_path(&store, &noise_hash)).unwrap(), noise);
        assert!(!store.object_paths(&noise_hash)[1].exists());
        let stats = store.stats().unwrap();
        assert_eq!(stats.objects, 2);
        assert!(stats.object_bytes < noise.len() as u64 + text.len() as u64 / 100);

        // Not sent again, not even after a restart, and the same as before.
        assert!(!store.put_chunk(&text_hash, &text).unwrap());
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(
            store.missing_chunks(&[text_hash.clone(), noise_hash.clone()]).unwrap(),
            [""; 0]
        );
        assert_eq!(store.get_chunk(&text_hash).unwrap(), text);
        assert_eq!(store.get_chunk(&noise_hash).unwrap(), noise);
    }

    #[test]
    fn damaged_compressed_chunks_are_found_and_replaced() {
        let (_dir, store) = store();
        let text = b"0123456789".repeat(1000);
        let hash = stored(&store, &text);
        let [_, packed] = store.object_paths(&hash);
        let good = std::fs::read(&packed).unwrap();
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 1;

        let wanted = [hash.clone()];
        for bad in [&b""[..], b"rotten", &good[..good.len() / 2], &flipped] {
            std::fs::write(&packed, bad).unwrap();
            assert_eq!(store.bad_chunks(&wanted).unwrap(), wanted);
            assert_eq!(store.missing_chunks(&wanted).unwrap(), wanted);
            assert!(store.put_chunk(&hash, &text).unwrap());
            store.settle().unwrap();
            assert_eq!(store.get_chunk(&hash).unwrap(), text);
        }
    }

    #[test]
    fn compressed_chunks_outlive_a_restart_and_are_collected() {
        let (dir, store) = store();
        let text = b"0123456789".repeat(1000);
        let hash = blake3::hash(&text).to_hex().to_string();
        store.put_chunk(&hash, &text).unwrap();
        assert!(!store.object_paths(&hash)[1].exists(), "not before the disk has it");
        assert_eq!(store.get_chunk(&hash).unwrap(), text);

        let store = Store::open(dir.path()).unwrap();
        let [_, packed] = store.object_paths(&hash);
        assert_eq!(store.get_chunk(&hash).unwrap(), text);
        let old = filetime::FileTime::from_system_time(SystemTime::now() - GC_GRACE * 2);
        filetime::set_file_mtime(&packed, old).unwrap();
        assert_eq!(store.collect_garbage().unwrap().removed_objects, 1);
        assert!(!packed.exists());
    }

    #[test]
    fn each_compression_is_smaller_than_the_one_before() {
        let (dir, store) = store();
        assert_eq!(store.settings().compression, Compression::Balanced);
        // Real text: what the levels save on made-up patterns says little.
        let text = include_str!("store.rs");
        let size = |compression| {
            store.set_settings(ServerSettings { compression }).unwrap();
            // Each needs contents of its own, or it is there already.
            let data = format!("{compression:?}\n{text}");
            let hash = stored(&store, data.as_bytes());
            assert_eq!(store.get_chunk(&hash).unwrap(), data.as_bytes());
            store.object_paths(&hash)[1].metadata().unwrap().len()
        };
        let sizes = [Compression::Speed, Compression::Balanced, Compression::Size].map(size);
        assert!(sizes[0] > sizes[1] && sizes[1] > sizes[2], "{sizes:?}");

        let reopened = || Store::open(dir.path()).unwrap().settings().compression;
        assert_eq!(reopened(), Compression::Size);
        std::fs::write(dir.path().join("settings.json"), "{").unwrap();
        assert_eq!(reopened(), Compression::Balanced);
    }
}
