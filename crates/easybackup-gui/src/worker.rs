//! Background work.
//!
//! Every server call blocks, so each job runs on its own thread and reports
//! back through a channel. The UI thread only ever drains that channel, which
//! keeps the window responsive while a multi-gigabyte backup is running.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;

use easybackup_core::Error;
use easybackup_core::backup::{self, BackupOptions, BackupOutcome, Progress};
use easybackup_core::client::Client;
use easybackup_core::manifest::{Snapshot, SnapshotSummary};
use easybackup_core::protocol::{
    GcReport, Identity, NewClientResponse, RegisterRequest, ServerInfo, ServerStats,
};
use easybackup_core::restore::{self, RestoreOptions, RestoreOutcome, RestoreProgress};
use easybackup_core::tls::Fingerprint;
use easybackup_core::util::format_bytes;

use crate::helper::{Access, Operation, Reply, Settings};

/// A request from the UI to the worker.
pub enum Job {
    Connect,
    ListSnapshots {
        repo: Option<String>,
    },
    LoadSnapshot {
        repo: String,
        id: String,
    },
    Backup(Box<BackupOptions>),
    Restore {
        snapshot: Arc<Snapshot>,
        options: Box<RestoreOptions>,
    },
    Forget {
        repo: String,
        id: String,
    },
    CollectGarbage,
    Register(Box<RegisterRequest>),
    /// Runs a scheduled job from the config file right away.
    RunScheduled {
        access: Access,
        name: String,
    },
    InstallAgent(Access),
    RestartAgent(Access),
    RemoveAgent(Access),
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
            Job::Register(request) => format!("registering {}…", request.name),
            Job::CollectGarbage => "collecting garbage…".into(),
            Job::RunScheduled { name, .. } => format!("running {name}…"),
            Job::InstallAgent(_) => "switching scheduled backups on…".into(),
            Job::RestartAgent(_) => "restarting scheduled backups…".into(),
            Job::RemoveAgent(_) => "switching scheduled backups off…".into(),
        }
    }
}

/// A result or progress report from the worker.
pub enum Event {
    /// Storage totals are for administrators only.
    Connected(Box<ServerInfo>, Box<Identity>, Option<ServerStats>),
    Snapshots(Vec<SnapshotSummary>),
    Snapshot(Box<Snapshot>),
    Progress {
        text: String,
        fraction: Option<f32>,
    },
    BackupFinished(Box<BackupOutcome>),
    RestoreFinished(Box<RestoreOutcome>),
    Forgotten(String),
    GarbageCollected(GcReport),
    Registered(Box<NewClientResponse>),
    /// The agent was installed or removed; carries what to tell the user.
    AgentChanged(String),
    /// The server's certificate has to be confirmed before anything is sent.
    Untrusted {
        fingerprint: Fingerprint,
        changed: bool,
    },
    /// An administrator agreed.
    Unlocked(Access, Box<Settings>),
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
        match result {
            Ok(()) => {}
            Err(Error::UntrustedServer { fingerprint, pinned, .. }) => {
                send(Event::Untrusted { fingerprint, changed: pinned.is_some() })
            }
            Err(error) => send(Event::Failed(error.to_string())),
        }
    });
}

/// Asks for an administrator, without holding up the window meanwhile.
pub fn unlock(events: Sender<Event>, repaint: impl Fn() + Send + 'static) {
    thread::spawn(move || {
        let unlocked = Access::unlock().and_then(|access| Ok((access.read(true)?, access)));
        let _ = events.send(match unlocked {
            Ok((settings, access)) => Event::Unlocked(access, Box::new(settings)),
            Err(error) => Event::Failed(error.to_string()),
        });
        repaint();
    });
}

fn execute(job: Job, client: &Client, send: &impl Fn(Event)) -> Result<(), Error> {
    let progress = |text: String, fraction: Option<f32>| send(Event::Progress { text, fraction });
    match job {
        Job::Connect => {
            let info = client.info()?;
            let identity = match client.whoami() {
                Err(Error::Server { status: 401, .. }) => {
                    return Err(Error::other(
                        "the server does not know this machine: click Register… to add it, or \
                         again if its token was revoked",
                    ));
                }
                result => result?,
            };
            let stats = if identity.admin { Some(client.stats()?) } else { None };
            send(Event::Connected(Box::new(info), Box::new(identity), stats));
        }
        Job::ListSnapshots { repo } => {
            let snapshots = client.snapshots(repo.as_deref())?;
            send(Event::Snapshots(snapshots));
        }
        Job::LoadSnapshot { repo, id } => {
            let snapshot = client.snapshot(&repo, &id)?;
            send(Event::Snapshot(Box::new(snapshot)));
        }
        Job::Backup(options) => {
            let outcome = backup::backup(client, &options, &mut backup_progress(&progress))?;
            send(Event::BackupFinished(Box::new(outcome)));
        }
        Job::Restore { snapshot, options } => {
            let outcome =
                restore::restore_manifest(client, &snapshot, &options, &mut |progress| {
                    match progress {
                        RestoreProgress::Fetching => {
                            send(Event::Progress { text: "fetching…".into(), fraction: None })
                        }
                        RestoreProgress::Planned { entries, bytes } => send(Event::Progress {
                            text: format!("{entries} entries, {}", format_bytes(bytes)),
                            fraction: Some(0.0),
                        }),
                        RestoreProgress::File { path, index, total } => send(Event::Progress {
                            text: path,
                            fraction: Some(fraction(index, total)),
                        }),
                        RestoreProgress::Wrote { .. } => {}
                    }
                })?;
            send(Event::RestoreFinished(Box::new(outcome)));
        }
        Job::Forget { repo, id } => {
            client.delete_snapshot(&repo, &id)?;
            send(Event::Forgotten(id));
        }
        Job::CollectGarbage => {
            let report = client.collect_garbage()?;
            send(Event::GarbageCollected(report));
        }
        Job::Register(request) => {
            let registered = client.register(&request)?;
            send(Event::Registered(Box::new(registered)));
        }
        Job::RunScheduled { access, name } => {
            report(access.call(Operation::RunJob(name), &progress)?, send)
        }
        Job::InstallAgent(access) => {
            // Better to fail here than quietly in the agent's log.
            client.whoami()?;
            report(access.call(Operation::InstallAgent, &progress)?, send);
        }
        Job::RestartAgent(access) => report(access.call(Operation::RestartAgent, &progress)?, send),
        Job::RemoveAgent(access) => report(access.call(Operation::RemoveAgent, &progress)?, send),
    }
    Ok(())
}

fn report(reply: Reply, send: &impl Fn(Event)) {
    match reply {
        Reply::BackedUp(outcome) => send(Event::BackupFinished(outcome)),
        Reply::Done(message) => send(Event::AgentChanged(message)),
        // Not answers to any of the above.
        Reply::Settings(_) | Reply::Failed(_) | Reply::Progress { .. } => {}
    }
}

/// Puts the progress of a backup into words, for a status bar.
pub fn backup_progress(show: &dyn Fn(String, Option<f32>)) -> impl FnMut(Progress) + '_ {
    let mut uploaded = 0u64;
    move |progress| match progress {
        Progress::Scanning => show("scanning…".into(), None),
        Progress::Scanned { entries, bytes } => {
            show(format!("{entries} entries, {}", format_bytes(bytes)), Some(0.0))
        }
        Progress::File { path, index, total } => show(path, Some(fraction(index, total))),
        Progress::Uploaded { bytes } => {
            uploaded += bytes;
            show(format!("uploaded {}", format_bytes(uploaded)), None);
        }
        Progress::Storing => show("storing the manifest…".into(), Some(1.0)),
    }
}

fn fraction(index: usize, total: usize) -> f32 {
    if total == 0 { 0.0 } else { index as f32 / total as f32 }
}
