use std::path::{Path, PathBuf};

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
            Error::Server { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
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
