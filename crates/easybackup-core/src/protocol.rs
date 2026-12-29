//! Wire types shared by the client and the server.
//!
//! ```text
//! GET    /v1/info                          server identity and protocol version
//! GET    /v1/whoami                        who the presented credentials belong to
//! POST   /v1/session                       sign in with a password, get a cookie
//! DELETE /v1/session                       sign out
//! POST   /v1/setup                         create the first account, on a new server
//! POST   /v1/register                      add a client with a name and password
//! GET    /v1/repos                         repositories known to the server
//! POST   /v1/repos/{repo}/chunks/missing   which of these chunks must be uploaded
//! PUT    /v1/chunks/{hash}                 upload one chunk (body = raw bytes)
//! GET    /v1/chunks/{hash}                 download one chunk
//! GET    /v1/snapshots                     list snapshots across repositories
//! POST   /v1/repos/{repo}/snapshots        store a manifest, creating the repo
//! GET    /v1/repos/{repo}/snapshots        list snapshots in one repository
//! GET    /v1/repos/{repo}/snapshots/{id}   fetch a full manifest
//! DELETE /v1/repos/{repo}/snapshots/{id}   forget a snapshot (administrators)
//! GET    /v1/stats                         storage totals (administrators)
//! POST   /v1/maintenance/gc                delete unused chunks (administrators)
//! POST   /v1/session/password              change your own password
//! GET    /v1/users                         list accounts (signed-in administrators)
//! POST   /v1/users                         add an account (signed-in administrators)
//! DELETE /v1/users/{name}                  remove an account (signed-in administrators)
//! PUT    /v1/users/{name}/password         reset a password (signed-in administrators)
//! GET    /v1/clients                       list clients (people)
//! POST   /v1/clients                       add a client (people)
//! DELETE /v1/clients/{name}                revoke a client (people)
//! PUT    /v1/repos/{repo}/owner            hand a repository over (signed-in administrators)
//! ```
//!
//! Administrators see every repository, clients the one they belong to, and
//! other people the ones they own.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    pub protocol: u32,
    /// Whether the server requires a token or a password.
    #[serde(default)]
    pub auth_required: bool,
    /// Whether anybody has an account to sign in to the web interface with.
    #[serde(default)]
    pub has_users: bool,
    /// Whether this is a new server, whose first visitor creates the
    /// administrator account.
    #[serde(default)]
    pub needs_setup: bool,
    /// Largest chunk the server will accept, in bytes.
    #[serde(default)]
    pub max_chunk_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityKind {
    /// The server lets everyone in.
    Anonymous,
    /// A full-access token.
    Token,
    /// A person, signed in with a password.
    User,
    /// A machine, with a token of its own.
    Client,
}

/// Who the server takes the caller to be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub kind: IdentityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The only repository the caller may use; absent if it may use any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Whether the caller may delete snapshots and manage the server.
    #[serde(default)]
    pub admin: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SignInRequest {
    pub username: String,
    pub password: String,
}

/// A person's account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInfo {
    pub name: String,
    pub admin: bool,
    pub created_at: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct NewUserRequest {
    pub name: String,
    pub password: String,
    #[serde(default)]
    pub admin: bool,
}

/// An administrator giving somebody a new password.
#[derive(Clone, Serialize, Deserialize)]
pub struct SetPasswordRequest {
    pub password: String,
}

/// Somebody changing their own password.
#[derive(Clone, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current: String,
    pub password: String,
}

/// A machine that may store backups in one repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    pub repo: String,
    /// The person whose repository it is; absent if only administrators see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    /// When its repository last got a snapshot, by the server's clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup: Option<String>,
    /// How many days may pass without one; any number if zero.
    #[serde(default)]
    pub late_after_days: u32,
    /// Whether more have passed.
    #[serde(default)]
    pub late: bool,
}

/// Says after how many days without a backup a machine is late; never, if zero.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetLateAfterRequest {
    pub days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewClientRequest {
    pub name: String,
    /// Defaults to the client's name.
    #[serde(default)]
    pub repo: Option<String>,
}

/// Adds the calling machine as a client, for the person who types their name
/// and password on it.
#[derive(Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    /// Name for the client.
    pub name: String,
    /// Defaults to the client's name.
    #[serde(default)]
    pub repo: Option<String>,
}

/// Says whose repository it is from now on; nobody's, if left out.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetOwnerRequest {
    #[serde(default)]
    pub owner: Option<String>,
}

/// The only time a client's token is ever shown.
#[derive(Clone, Serialize, Deserialize)]
pub struct NewClientResponse {
    pub client: ClientInfo,
    pub token: String,
    /// Fingerprint the client should pin, if the server signed its own certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoInfo {
    pub name: String,
    /// The person who sees it besides the administrators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub snapshots: u64,
    /// RFC 3339 timestamp of the most recent snapshot, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_snapshot: Option<String>,
    /// How many snapshots are kept; all of them if left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
}

/// How many snapshots to keep of each folder of a machine: the last one of each
/// of this many days, weeks and months. Nothing else survives its first day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    pub daily: u32,
    pub weekly: u32,
    pub monthly: u32,
}

/// `GET` and `PUT /v1/retention`: what happens to old snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionRules {
    /// For every repository without a rule of its own; `None` keeps everything.
    pub default: Option<Retention>,
    /// Here too, `None` keeps everything.
    #[serde(default)]
    pub repos: BTreeMap<String, Option<Retention>>,
}

impl RetentionRules {
    pub fn for_repo(&self, repo: &str) -> Option<Retention> {
        self.repos.get(repo).copied().unwrap_or(self.default)
    }
}

/// `POST /v1/retention/preview`: what rules would delete if they applied now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPreview {
    pub due: u64,
    pub snapshots: u64,
}

/// How hard the server works to make new data smaller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    Speed,
    #[default]
    Balanced,
    Size,
}

/// What administrators can set for the whole server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSettings {
    #[serde(default)]
    pub compression: Compression,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerStats {
    pub repos: u64,
    pub snapshots: u64,
    pub objects: u64,
    pub object_bytes: u64,
}

/// How many chunks one `chunks/missing` may name.
pub const MAX_ASKED_CHUNKS: usize = 10_000;

/// The largest manifest the server accepts, enough for a few million files.
pub const MAX_MANIFEST_BYTES: usize = 512 * 1024 * 1024;

/// How many chunks one `chunks/check` may name: the server reads all of them
/// before it answers.
pub const MAX_CHECKED_CHUNKS: usize = 64;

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
