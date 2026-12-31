//! Reads everything the server stores, about once a month, to find out what the
//! disk has damaged while a machine may still have the same data.
//!
//! A chunk that is damaged is set aside, as for `easybackup verify`, so that the
//! next backup of the same data stores it again. Which snapshots miss something
//! is not for this to say: [`Store::measure`](crate::store::Store::measure) looks
//! at all of them anyway.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use easybackup_core::protocol::CheckInfo;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::store::{Store, StoreError};

/// From the start of one check to that of the next.
const CHECK_EVERY: SignedDuration = SignedDuration::from_hours(30 * 24);

/// Chunks are in directories by the first two digits of their hash. One is
/// checked at a time, and a restart goes on with the one it was at.
const SHARDS: u16 = 256;

/// Rests nine times as long as it reads, so that backups hardly notice.
const REST_FACTOR: u32 = 9;
/// Shorter rests add up first.
const SHORTEST_REST: Duration = Duration::from_millis(50);

/// Machines that waited for the server to start go first.
const FIRST_WAIT: Duration = Duration::from_secs(60);
/// How long to wait when there is nothing to do, or something is in the way.
const WAIT: Duration = Duration::from_secs(60 * 60);

/// How far the check has come, as it is stored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    started_at: Option<Timestamp>,
    /// How many directories are done.
    done: u16,
    finished_at: Option<Timestamp>,
    #[serde(skip)]
    problem: Option<String>,
}

impl Progress {
    fn is_due(&self, now: Timestamp) -> bool {
        // A clock that was far ahead once must not put this off for years.
        let is_time = |started| {
            let since = now.duration_since(started);
            since >= CHECK_EVERY || since < SignedDuration::from_hours(-24)
        };
        self.started_at.is_none_or(is_time)
    }

    fn under_way(&self) -> bool {
        self.started_at.is_some() && self.done < SHARDS
    }

    fn info(&self) -> CheckInfo {
        CheckInfo {
            started_at: self.started_at.map(|time| time.to_string()),
            percent: u32::from(self.done.min(SHARDS)) * 100 / u32::from(SHARDS),
            finished_at: self.finished_at.map(|time| time.to_string()),
            problem: self.problem.clone(),
        }
    }
}

/// Where the check is.
#[derive(Debug, Default)]
pub struct Check(Mutex<Progress>);

impl Check {
    pub fn new(progress: Progress) -> Self {
        Self(Mutex::new(progress))
    }

    pub fn info(&self) -> CheckInfo {
        self.current().info()
    }

    fn current(&self) -> Progress {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set(&self, store: &Store, progress: Progress) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = progress.clone();
        // It is only that a restart starts over.
        if let Err(error) = store.write_check(&progress) {
            tracing::warn!(%error, "could not note how far the check of stored data is");
        }
    }
}

/// Reads one directory of chunks, if a check is due or under way. Returns how
/// long to wait before the next.
pub fn step(store: &Store, now: Timestamp, rest: impl FnMut(Duration)) -> Duration {
    let mut progress = store.check().current();
    if !progress.under_way() {
        if !progress.is_due(now) {
            return WAIT;
        }
        tracing::info!("checking everything that is stored");
        progress = Progress { started_at: Some(now), done: 0, ..progress };
    }
    let result = check_shard(store, progress.done, rest);
    progress.problem = result.as_ref().err().map(ToString::to_string);
    if let Err(error) = result {
        // Such as a disk that is not there. To go on would call it all checked.
        tracing::error!(%error, "the check of stored data cannot go on; trying again later");
        store.check().set(store, progress);
        return WAIT;
    }
    progress.done += 1;
    if !progress.under_way() {
        progress.finished_at = Some(Timestamp::now().max(now));
        tracing::info!("everything that is stored has been checked");
    }
    store.check().set(store, progress);
    Duration::ZERO
}

fn check_shard(
    store: &Store,
    shard: u16,
    mut rest: impl FnMut(Duration),
) -> Result<(), StoreError> {
    let mut owed = Duration::ZERO;
    for hash in store.shard_chunks(&format!("{shard:02x}"))? {
        let started = Instant::now();
        match store.get_chunk(&hash) {
            // The store has noted and logged the damage. What is gone was not
            // needed any more.
            Ok(_) | Err(StoreError::Damaged(_) | StoreError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        owed += started.elapsed() * REST_FACTOR;
        if owed >= SHORTEST_REST {
            rest(owed);
            owed = Duration::ZERO;
        }
    }
    Ok(())
}

/// Checks everything again and again, for as long as the process lives.
pub fn keep_checking(store: Arc<Store>) {
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_WAIT);
        loop {
            std::thread::sleep(step(&store, Timestamp::now(), std::thread::sleep));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(store: &Store, now: Timestamp) -> u32 {
        let mut steps = 0;
        while step(store, now, |_| {}).is_zero() {
            steps += 1;
        }
        steps
    }

    #[test]
    fn everything_is_checked_once_a_month() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let start = Timestamp::now();
        assert_eq!(run(&store, start), u32::from(SHARDS));
        let info = store.check().info();
        assert_eq!((info.percent, info.problem), (100, None));
        assert!(info.finished_at.is_some());
        assert_eq!(run(&store, start + SignedDuration::from_hours(29 * 24)), 0);
        assert_eq!(run(&store, start + CHECK_EVERY), u32::from(SHARDS));
        // The clock was wrong until now.
        assert_eq!(run(&store, start - SignedDuration::from_hours(48)), u32::from(SHARDS));
    }

    #[test]
    fn a_restart_goes_on_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let start = Timestamp::now();
        let store = Store::open(dir.path()).unwrap();
        for _ in 0..64 {
            assert!(step(&store, start, |_| {}).is_zero());
        }
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        let info = store.check().info();
        assert_eq!((info.percent, info.finished_at), (25, None));
        assert_eq!(run(&store, start), u32::from(SHARDS) - 64);
    }

    #[test]
    fn what_cannot_be_read_is_not_called_checked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        // Not a directory, so it cannot be listed, whoever runs this.
        std::fs::write(dir.path().join("objects/02"), b"").unwrap();
        assert_eq!(run(&store, Timestamp::now()), 2);
        let info = store.check().info();
        assert!(info.problem.is_some() && info.finished_at.is_none(), "{info:?}");
        std::fs::remove_file(dir.path().join("objects/02")).unwrap();
        run(&store, Timestamp::now());
        let info = store.check().info();
        assert!(info.problem.is_none() && info.finished_at.is_some(), "{info:?}");
    }
}
