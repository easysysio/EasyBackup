//! Wire types shared by the client and the server.
//!
//! The transport is plain HTTP so that any reverse proxy, VPN or TLS
//! terminator can sit in front of the server without EasyBackup knowing.
//!
//! ```text
//! GET    /v1/info                          server identity and protocol version
//! GET    /v1/repos                         repositories known to the server
//! POST   /v1/repos/{repo}/chunks/missing   which of these chunks must be uploaded
//! PUT    /v1/chunks/{hash}                 upload one chunk (body = raw bytes)
//! GET    /v1/chunks/{hash}                 download one chunk
//! GET    /v1/snapshots                     list snapshots across repositories
//! POST   /v1/repos/{repo}/snapshots        store a manifest, creating the repo
//! GET    /v1/repos/{repo}/snapshots        list snapshots in one repository
//! GET    /v1/repos/{repo}/snapshots/{id}   fetch a full manifest
//! DELETE /v1/repos/{repo}/snapshots/{id}   forget a snapshot
//! GET    /v1/stats                         storage totals
//! POST   /v1/maintenance/gc                delete chunks no snapshot references
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    pub protocol: u32,
    /// Whether the server requires an access token.
    #[serde(default)]
    pub auth_required: bool,
    /// Largest chunk the server will accept, in bytes.
    #[serde(default)]
    pub max_chunk_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoInfo {
    pub name: String,
    pub snapshots: u64,
    /// RFC 3339 timestamp of the most recent snapshot, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_snapshot: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerStats {
    pub repos: u64,
    pub snapshots: u64,
    pub objects: u64,
    pub object_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingChunksRequest {
    pub hashes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingChunksResponse {
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GcReport {
    pub removed_objects: u64,
    pub freed_bytes: u64,
    pub kept_objects: u64,
}

/// The body every failing response carries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}
