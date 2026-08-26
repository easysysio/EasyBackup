//! Background work.
//!
//! Every server call blocks, so each job runs on its own thread and reports
//! back through a channel. The UI thread only ever drains that channel, which
//! keeps the window responsive while a multi-gigabyte backup is running.

use std::sync::mpsc::Sender;
use std::thread;

use easybackup_core::backup::{self, BackupOptions, BackupOutcome, Progress};
use easybackup_core::client::Client;
use easybackup_core::manifest::{Snapshot, SnapshotSummary};
use easybackup_core::protocol::{GcReport, ServerInfo, ServerStats};
use easybackup_core::restore::{self, RestoreOptions, RestoreOutcome, RestoreProgress};
use easybackup_core::util::format_bytes;

/// A request from the UI to the worker.
pub enum Job {
    Connect,
    ListSnapshots { repo: Option<String> },
    LoadSnapshot { repo: String, id: String },
    Backup(Box<BackupOptions>),
    Restore { snapshot: Box<Snapshot>, options: Box<RestoreOptions> },
    Forget { repo: String, id: String },
    CollectGarbage,
}

impl Job {
    /// What the status bar shows while this job runs.
    pub fn label(&self) -> String {
        match self {
            Job::Connect => "connecting…".into(),
            Job::ListSnapshots { .. } => "loading snapshots…".into(),
            Job::LoadSnapshot { .. } => "loading the snapshot…".into(),
            Job::Backup(options) => format!("backing up {}", options.source.display()),
            Job::Restore { options, .. } => format!("restoring into {}", options.target.display()),
            Job::Forget { .. } => "forgetting the snapshot…".into(),
            Job::CollectGarbage => "collecting garbage…".into(),
        }
    }
}

/// A result or progress report from the worker.
pub enum Event {
    Connected(Box<ServerInfo>, Box<ServerStats>),
    Snapshots(Vec<SnapshotSummary>),
    Snapshot(Box<Snapshot>),
    Progress { text: String, fraction: Option<f32> },
    BackupFinished(Box<BackupOutcome>),
    RestoreFinished(Box<RestoreOutcome>),
    Forgotten(String),
    GarbageCollected(GcReport),
    Failed(String),
}

/// Runs `job` on a new thread, reporting through `events`.
///
/// `repaint` wakes the UI thread, which is otherwise asleep between frames.
pub fn spawn(job: Job, client: Client, events: Sender<Event>, repaint: impl Fn() + Send + 'static) {
    thread::spawn(move || {
        let send = |event: Event| {
            // A closed channel means the window is gone; the job can stop caring.
            let _ = events.send(event);
            repaint();
        };

        let result = execute(job, &client, &send);
        if let Err(message) = result {
            send(Event::Failed(message));
        }
    });
}

fn execute(job: Job, client: &Client, send: &impl Fn(Event)) -> Result<(), String> {
    match job {
        Job::Connect => {
            let info = client.info().map_err(|e| e.to_string())?;
            let stats = client.stats().map_err(|e| e.to_string())?;
            send(Event::Connected(Box::new(info), Box::new(stats)));
        }
        Job::ListSnapshots { repo } => {
            let snapshots = client.snapshots(repo.as_deref()).map_err(|e| e.to_string())?;
            send(Event::Snapshots(snapshots));
        }
        Job::LoadSnapshot { repo, id } => {
            let snapshot = client.snapshot(&repo, &id).map_err(|e| e.to_string())?;
            send(Event::Snapshot(Box::new(snapshot)));
        }
        Job::Backup(options) => {
            let mut uploaded = 0u64;
            let mut total_entries = 0usize;
            let outcome = backup::backup(client, &options, &mut |progress| match progress {
                Progress::Scanning => {
                    send(Event::Progress { text: "scanning…".into(), fraction: None })
                }
                Progress::Scanned { entries, bytes } => {
                    total_entries = entries;
                    send(Event::Progress {
                        text: format!("{entries} entries, {}", format_bytes(bytes)),
                        fraction: Some(0.0),
                    });
                }
                Progress::File { path, index, total } => {
                    send(Event::Progress { text: path, fraction: Some(fraction(index, total)) })
                }
                Progress::Uploaded { bytes } => {
                    uploaded += bytes;
                    send(Event::Progress {
                        text: format!("uploaded {}", format_bytes(uploaded)),
                        fraction: None,
                    });
                }
                Progress::Storing => send(Event::Progress {
                    text: "storing the manifest…".into(),
                    fraction: Some(1.0),
                }),
            })
            .map_err(|e| e.to_string())?;
            send(Event::BackupFinished(Box::new(outcome)));
        }
        Job::Restore { snapshot, options } => {
            let outcome = restore::restore_manifest(client, &snapshot, &options, &mut |progress| {
                match progress {
                    RestoreProgress::Fetching => {
                        send(Event::Progress { text: "fetching…".into(), fraction: None })
                    }
                    RestoreProgress::Planned { entries, bytes } => send(Event::Progress {
                        text: format!("{entries} entries, {}", format_bytes(bytes)),
                        fraction: Some(0.0),
                    }),
                    RestoreProgress::File { path, index, total } => {
                        send(Event::Progress { text: path, fraction: Some(fraction(index, total)) })
                    }
                    RestoreProgress::Wrote { .. } => {}
                }
            })
            .map_err(|e| e.to_string())?;
            send(Event::RestoreFinished(Box::new(outcome)));
        }
        Job::Forget { repo, id } => {
            client.delete_snapshot(&repo, &id).map_err(|e| e.to_string())?;
            send(Event::Forgotten(id));
        }
        Job::CollectGarbage => {
            let report = client.collect_garbage().map_err(|e| e.to_string())?;
            send(Event::GarbageCollected(report));
        }
    }
    Ok(())
}

fn fraction(index: usize, total: usize) -> f32 {
    if total == 0 { 0.0 } else { index as f32 / total as f32 }
}
