//! The snapshot manifest: the portable description of one backup run.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Bumped only for changes the other side cannot ignore.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Dir,
    File,
    Symlink,
}

/// One filesystem object inside a snapshot.
///
/// `path` is always relative to the snapshot root and uses `/` separators, so a
/// backup taken on Windows restores cleanly onto Linux and vice versa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
    #[serde(default)]
    pub size: u64,
    /// Unix permission bits. Absent for snapshots taken on Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// Modification time in whole seconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    /// Content addresses of this file's chunks, in order. Empty for other kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<String>,
    /// Link target, for `EntryKind::Symlink`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    /// Total logical size of every file in the snapshot.
    pub total_bytes: u64,
    /// Chunk references written into the manifest.
    pub chunks: u64,
    /// Distinct chunks in this snapshot.
    pub unique_chunks: u64,
    /// Chunk bytes actually sent to the server (the rest were deduplicated).
    pub uploaded_bytes: u64,
    /// What could not be read, and so is not in the snapshot.
    #[serde(default)]
    pub skipped: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub repo: String,
    /// Machine the backup was taken on.
    pub hostname: String,
    /// The directory that was backed up, as written on the source machine.
    pub root: String,
    /// Set when only this one file in `root` was backed up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// RFC 3339 timestamp.
    pub created_at: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub stats: Stats,
    #[serde(default = "default_protocol")]
    pub protocol: u32,
}

fn default_protocol() -> u32 {
    PROTOCOL_VERSION
}

impl SnapshotSummary {
    /// What was backed up, for people to read.
    pub fn source(&self) -> String {
        source(&self.root, self.file.as_deref())
    }
}

fn source(root: &str, file: Option<&str>) -> String {
    let Some(file) = file else { return root.to_string() };
    // It may be from another system than this one.
    let separator = if root.contains('\\') && !root.contains('/') { '\\' } else { '/' };
    format!("{}{separator}{file}", root.trim_end_matches(separator))
}

impl Snapshot {
    /// [`SnapshotSummary::source`].
    pub fn source(&self) -> String {
        source(&self.root, self.file.as_deref())
    }

    pub fn summary(&self) -> SnapshotSummary {
        SnapshotSummary {
            id: self.id.clone(),
            repo: self.repo.clone(),
            hostname: self.hostname.clone(),
            root: self.root.clone(),
            file: self.file.clone(),
            created_at: self.created_at.clone(),
            tags: self.tags.clone(),
            stats: self.stats.clone(),
        }
    }

    /// Every distinct chunk this snapshot depends on.
    pub fn chunk_hashes(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().flat_map(|e| e.chunks.iter().map(String::as_str))
    }
}

/// A snapshot without its entry list — what listings return.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub id: String,
    pub repo: String,
    pub hostname: String,
    pub root: String,
    /// Set when only this one file in `root` was backed up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub stats: Stats,
}

/// Converts a relative path into the manifest's portable `/`-separated form.
///
/// Rejects absolute paths and any `..` component so that a manifest can never
/// describe a location outside the snapshot root.
pub fn to_portable(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    Error::other(format!("path {} is not valid UTF-8", path.display()))
                })?;
                parts.push(part);
            }
            Component::CurDir => {}
            _ => {
                return Err(Error::other(format!(
                    "path {} must be relative and free of `..`",
                    path.display()
                )));
            }
        }
    }
    Ok(parts.join("/"))
}

/// True when this system can hold a file of this name.
///
/// `:` and `\\` are ordinary characters in Unix file names, but on Windows they
/// select a drive, a stream or a directory instead of naming a file.
pub fn is_representable(portable: &str) -> bool {
    !(cfg!(windows) && portable.contains([':', '\\']))
}

/// Resolves a manifest path against a restore target.
///
/// This is the trust boundary for restores: manifests come from the server, so
/// a hostile or corrupted one must not be able to write outside `base`.
pub fn resolve_under(base: &Path, portable: &str) -> Result<PathBuf> {
    if portable.is_empty() {
        return Ok(base.to_path_buf());
    }
    let mut out = base.to_path_buf();
    for part in portable.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(Error::other(format!("manifest contains an unsafe path: {portable}")));
        }
        if !is_representable(part) || part.contains('\0') {
            return Err(Error::other(format!("manifest contains an unsafe path: {portable}")));
        }
        out.push(part);
    }
    Ok(out)
}

/// Repository names end up as directory names on the server, so keep them dull.
pub fn validate_repo_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(Error::Config(format!(
            "repository name must be 1-64 characters, got {} characters",
            name.len()
        )));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return Err(Error::Config(format!(
            "repository name `{name}` may only contain letters, digits, '-', '_' and '.'"
        )));
    }
    if name.starts_with('.') {
        return Err(Error::Config("repository name may not start with '.'".into()));
    }
    Ok(())
}

/// Chunk hashes are used as file names on the server; accept only hex digests.
pub fn validate_hash(hash: &str) -> Result<()> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err(Error::other(format!("`{hash}` is not a valid chunk address")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_paths_use_forward_slashes() {
        let path: PathBuf = ["a", "b", "c.txt"].iter().collect();
        assert_eq!(to_portable(&path).unwrap(), "a/b/c.txt");
    }

    #[test]
    fn portable_paths_reject_traversal() {
        assert!(to_portable(Path::new("../secrets")).is_err());
        assert!(to_portable(Path::new("/etc/passwd")).is_err());
    }

    #[test]
    fn resolve_under_rejects_escapes() {
        let base = Path::new("/restore");
        assert_eq!(resolve_under(base, "a/b").unwrap(), Path::new("/restore/a/b"));
        for hostile in ["../etc/passwd", "a/../../b", "a//b", "..", "a/b/", "/etc", "a\0"] {
            assert!(resolve_under(base, hostile).is_err(), "{hostile} should be rejected");
        }
        // Harmless names on Unix, but ways out of the target on Windows.
        for name in ["C:/x", "a\\b", "..\\up"] {
            assert_eq!(resolve_under(base, name).is_err(), cfg!(windows), "{name}");
        }
    }

    #[test]
    fn repo_names_are_restricted() {
        assert!(validate_repo_name("laptop-2026").is_ok());
        for bad in ["", "../etc", "has space", ".hidden", "sla/sh"] {
            assert!(validate_repo_name(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn hashes_must_be_lowercase_hex() {
        assert!(validate_hash(&"a".repeat(64)).is_ok());
        assert!(validate_hash(&"A".repeat(64)).is_err());
        assert!(validate_hash("abc").is_err());
        assert!(validate_hash(&"../".repeat(21)).is_err());
    }

    #[test]
    fn snapshots_round_trip_through_json() {
        let snapshot = Snapshot {
            id: "abc".into(),
            repo: "laptop".into(),
            hostname: "host".into(),
            root: "/home/me".into(),
            file: None,
            created_at: "2026-08-26T10:00:00Z".into(),
            tags: vec!["daily".into()],
            entries: vec![Entry {
                path: "notes.txt".into(),
                kind: EntryKind::File,
                size: 12,
                mode: Some(0o644),
                mtime: Some(1_700_000_000),
                chunks: vec!["a".repeat(64)],
                target: None,
            }],
            stats: Stats { files: 1, total_bytes: 12, ..Stats::default() },
            protocol: PROTOCOL_VERSION,
        };
        let json = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(serde_json::from_str::<Snapshot>(&json).unwrap(), snapshot);
    }

    #[test]
    fn a_single_file_is_named_in_full() {
        assert_eq!(source("/srv", None), "/srv");
        assert_eq!(source("/srv", Some("a.db")), "/srv/a.db");
        assert_eq!(source("/", Some("a.db")), "/a.db");
        assert_eq!(source(r"C:\data", Some("a.db")), r"C:\data\a.db");
    }
}
