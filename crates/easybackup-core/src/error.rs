use std::path::{Path, PathBuf};

use crate::tls::Fingerprint;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to encode or decode JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("could not reach the EasyBackup server: {0}")]
    Transport(String),

    #[error("{}", untrusted_message(url, fingerprint, pinned, reason))]
    UntrustedServer {
        url: String,
        /// What the server presented.
        fingerprint: Fingerprint,
        /// What the client was told to expect, if anything.
        pinned: Option<Fingerprint>,
        reason: String,
    },

    #[error("server returned {status}: {message}")]
    Server { status: u16, message: String },

    #[error("the server speaks an incompatible protocol: {0}")]
    Protocol(String),

    #[error("chunk {hash} failed verification (server sent data hashing to {actual})")]
    Integrity { hash: String, actual: String },

    #[error("invalid configuration: {0}")]
    Config(String),

    #[error("{0} was not found")]
    NotFound(String),

    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Error::Io { context: context.into(), source }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Error::Other(message.into())
    }

    /// True when retrying the same request later has a realistic chance of working.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Transport(_) => true,
            // 507: a full disk does not empty itself in a moment.
            Error::Server { status, .. } => *status == 429 || (*status >= 500 && *status != 507),
            _ => false,
        }
    }
}

fn untrusted_message(
    url: &str,
    fingerprint: &Fingerprint,
    pinned: &Option<Fingerprint>,
    reason: &str,
) -> String {
    match pinned {
        Some(pinned) => format!(
            "the certificate of {url} has CHANGED, so nothing was sent to it.\n  \
             expected {pinned}\n  received {fingerprint}\n\
             Someone may be impersonating the server. If you replaced its certificate yourself, \
             run `easybackup trust` to accept the new one"
        ),
        None => format!(
            "the certificate of {url} is not trusted yet, so nothing was sent to it ({reason}).\n  \
             fingerprint {fingerprint}\n\
             Compare that with the fingerprint the server prints when it starts, then run \
             `easybackup trust`"
        ),
    }
}

/// Helper for the very common "do IO on a path, name the path when it fails" pattern.
pub trait IoContext<T> {
    fn path_context(self, action: &str, path: &Path) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn path_context(self, action: &str, path: &Path) -> Result<T> {
        self.map_err(|source| Error::Io {
            context: format!("could not {action} {}", PathBuf::from(path).display()),
            source,
        })
    }
}
