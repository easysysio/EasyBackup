//! Shared foundation of EasyBackup.
//!
//! The same code backs the CLI, the GUI and anything else that talks to an
//! EasyBackup server: content-defined chunking, the snapshot manifest format,
//! the HTTP protocol, and the backup and restore engines.
//!
//! ```no_run
//! use easybackup_core::{backup::{self, BackupOptions}, config::ClientConfig};
//!
//! let config = ClientConfig::load()?;
//! let client = config.client()?;
//! let options = BackupOptions::new("laptop", "/home/me/documents");
//! let outcome = backup::backup(&client, &options, &mut |_progress| {})?;
//! println!("stored snapshot {}", outcome.summary.id);
//! # Ok::<(), easybackup_core::Error>(())
//! ```

pub mod agent;
pub mod backup;
pub mod chunker;
pub mod client;
pub mod config;
pub mod error;
pub mod manifest;
pub mod pattern;
pub mod privacy;
pub mod protocol;
pub mod restore;
pub mod schedule;
pub mod service;
pub mod tls;
pub mod util;

pub use client::Client;
pub use config::{BackupJob, ClientConfig};
pub use error::{Error, Result};
pub use manifest::{Entry, EntryKind, PROTOCOL_VERSION, Snapshot, SnapshotSummary};

/// Version of this build, shared by every binary in the workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
