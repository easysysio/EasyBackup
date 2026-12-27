//! Client-side configuration: where the server is, how to authenticate, and
//! what this machine backs up on a schedule.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::client::{Client, Trust};
use crate::error::{Error, IoContext, Result};
use crate::protocol::NewClientResponse;
use crate::schedule::Schedule;

/// Overrides the config file location entirely.
pub const CONFIG_PATH_ENV: &str = "EASYBACKUP_CONFIG";
pub const SERVER_ENV: &str = "EASYBACKUP_SERVER";
pub const TOKEN_ENV: &str = "EASYBACKUP_TOKEN";
pub const REPO_ENV: &str = "EASYBACKUP_REPO";
pub const FINGERPRINT_ENV: &str = "EASYBACKUP_FINGERPRINT";

/// A directory this machine backs up on a schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupJob {
    /// Unique on this machine; also tagged onto every snapshot the job makes.
    pub name: String,
    /// File or directory to back up. Absolute, as the agent runs elsewhere.
    pub path: PathBuf,
    pub schedule: Schedule,
    /// Repository to store into, when not the machine's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Excluded in addition to the machine-wide patterns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excludes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Kept in the config but not run by the agent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

impl BackupJob {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>, schedule: Schedule) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            schedule,
            repo: None,
            excludes: Vec::new(),
            tags: Vec::new(),
            paused: false,
        }
    }

    pub fn validate(&self) -> Result<()> {
        let valid_name = !self.name.is_empty()
            && self.name.len() <= 64
            && self.name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid_name {
            return Err(Error::Config(format!(
                "job name `{}` must be 1-64 letters, digits, '-', '_' or '.'",
                self.name
            )));
        }
        if !self.path.is_absolute() {
            return Err(Error::Config(format!(
                "job `{}` needs an absolute path, got `{}`",
                self.name,
                self.path.display()
            )));
        }
        if let Some(repo) = &self.repo {
            crate::manifest::validate_repo_name(repo)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    /// Base URL of the server, e.g. `https://backup.lan:8787`.
    pub server: Option<String>,
    /// Access token, sent as a bearer token.
    pub token: Option<String>,
    /// SHA-256 fingerprint of the one server certificate to accept. Without it,
    /// the certificate must come from a public authority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Permit unencrypted `http://` to other machines.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_http: bool,
    /// Repository to use when a command does not name one.
    pub repo: Option<String>,
    /// Glob patterns excluded from every backup from this machine.
    pub excludes: Vec<String>,
    /// Directories the agent backs up on a schedule.
    pub jobs: Vec<BackupJob>,
}

impl ClientConfig {
    /// Loads the config file, then lets environment variables override it.
    /// A missing file is not an error — it just means nothing is configured yet.
    pub fn load() -> Result<Self> {
        Self::load_at(&Self::path()?)
    }

    /// [`ClientConfig::load`], for a config file somewhere else.
    pub fn load_at(path: &Path) -> Result<Self> {
        let mut config = Self::stored_at(path)?;
        config.apply_env();
        Ok(config)
    }

    /// Exactly what the file says, for editing it: environment overrides are
    /// temporary and must not end up being saved.
    pub fn stored_at(path: &Path) -> Result<Self> {
        if path.exists() { Self::load_from(path) } else { Ok(Self::default()) }
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).path_context("read the config file", path)?;
        serde_json::from_str(&text).map_err(|e| {
            Error::Config(format!("{} is not valid EasyBackup config: {e}", path.display()))
        })
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::path()?)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        require_administrator_for(path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).path_context("create the config directory", parent)?;
            if path == Self::system_path() {
                restrict_to_administrators(parent)?;
            }
        }
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        // The file holds the access token, so nobody else may read it.
        crate::util::write_private(path, json.as_bytes())
            .path_context("write the config file", path)
    }

    /// Fails if [`ClientConfig::save_to`] would, without changing the file. For
    /// use before doing something whose result must not be lost.
    pub fn check_writable(path: &Path) -> Result<()> {
        require_administrator_for(path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).path_context("create the config directory", parent)?;
        }
        let probe = path.with_extension("probe");
        crate::util::write_private(&probe, b"")
            .and_then(|()| std::fs::remove_file(&probe))
            .path_context("write next to the config file", path)
    }

    /// The machine-wide config file, which `easybackup register` writes and an
    /// agent running as a system service uses. Only an administrator can write
    /// it: whoever controls it decides what a privileged process reads and where
    /// that is sent.
    pub fn system_path() -> PathBuf {
        if cfg!(windows) {
            let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
            PathBuf::from(base).join("EasyBackup").join("config.json")
        } else {
            PathBuf::from("/etc/easybackup/config.json")
        }
    }

    /// The config file to use: the machine's, once it has one, else the user's.
    pub fn path() -> Result<PathBuf> {
        if let Some(explicit) = std::env::var_os(CONFIG_PATH_ENV) {
            return Ok(PathBuf::from(explicit));
        }
        let system = Self::system_path();
        // Not being allowed to look means that there is something to see.
        if !matches!(system.try_exists(), Ok(false)) {
            return Ok(system);
        }
        Self::personal_path()
    }

    /// The current user's own config file.
    pub fn personal_path() -> Result<PathBuf> {
        Ok(config_dir()?.join("config.json"))
    }

    fn apply_env(&mut self) {
        if let Ok(server) = std::env::var(SERVER_ENV) {
            self.set_server(&server);
        }
        if let Ok(token) = std::env::var(TOKEN_ENV) {
            self.token = Some(token);
        }
        if let Ok(fingerprint) = std::env::var(FINGERPRINT_ENV) {
            self.fingerprint = Some(fingerprint);
        }
        if let Ok(repo) = std::env::var(REPO_ENV) {
            self.repo = Some(repo);
        }
    }

    /// Builds a client, or explains what is still missing.
    pub fn client(&self) -> Result<Client> {
        let server = self.server.as_deref().ok_or_else(|| {
            Error::Config(
                "no server configured — run `easybackup register <server>`, or \
                 `easybackup config set --server <url>`, or set EASYBACKUP_SERVER"
                    .into(),
            )
        })?;
        let trust = Trust {
            fingerprint: self.fingerprint.as_deref().map(str::parse).transpose()?,
            allow_http: self.allow_http,
        };
        Client::with_trust(server, self.token.clone(), trust)
    }

    /// Changes the server address. A pinned certificate belongs to one server,
    /// so moving to a different one forgets it.
    pub fn set_server(&mut self, server: &str) {
        let same = self.server.as_deref().map(|s| s.trim_end_matches('/'))
            == Some(server.trim_end_matches('/'));
        if !same {
            self.fingerprint = None;
        }
        self.server = Some(server.to_string());
    }

    /// Takes over what the server handed out when this machine was registered.
    pub fn use_registration(&mut self, registered: &NewClientResponse) {
        self.token = Some(registered.token.clone());
        self.repo = Some(registered.client.repo.clone());
    }

    pub fn job(&self, name: &str) -> Result<&BackupJob> {
        self.jobs
            .iter()
            .find(|job| job.name == name)
            .ok_or_else(|| Error::NotFound(format!("backup job `{name}`")))
    }

    pub fn job_mut(&mut self, name: &str) -> Result<&mut BackupJob> {
        self.jobs
            .iter_mut()
            .find(|job| job.name == name)
            .ok_or_else(|| Error::NotFound(format!("backup job `{name}`")))
    }

    pub fn add_job(&mut self, job: BackupJob) -> Result<()> {
        job.validate()?;
        if self.jobs.iter().any(|existing| existing.name == job.name) {
            return Err(Error::Config(format!("a job named `{}` already exists", job.name)));
        }
        self.jobs.push(job);
        Ok(())
    }

    pub fn remove_job(&mut self, name: &str) -> Result<BackupJob> {
        let index = self
            .jobs
            .iter()
            .position(|job| job.name == name)
            .ok_or_else(|| Error::NotFound(format!("backup job `{name}`")))?;
        Ok(self.jobs.remove(index))
    }

    /// Resolves the repository to act on: the command's choice, else the default.
    pub fn resolve_repo(&self, explicit: Option<&str>) -> Result<String> {
        let repo = explicit.or(self.repo.as_deref()).ok_or_else(|| {
            Error::Config(
                "no repository given — pass --repo or run `easybackup config set --repo <name>`"
                    .into(),
            )
        })?;
        crate::manifest::validate_repo_name(repo)?;
        Ok(repo.to_string())
    }
}

/// Windows lets anybody create the machine-wide directory, and whoever does
/// owns it. So that has to be refused here; elsewhere the system does it.
#[cfg(windows)]
fn require_administrator_for(path: &Path) -> Result<()> {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn IsUserAnAdmin() -> i32;
    }
    // SAFETY: takes no arguments and only looks at this process's own rights.
    if path != ClientConfig::system_path() || unsafe { IsUserAnAdmin() } != 0 {
        return Ok(());
    }
    Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        .path_context("change the machine-wide config file", path)
}

#[cfg(not(windows))]
fn require_administrator_for(_path: &Path) -> Result<()> {
    Ok(())
}

/// `%ProgramData%` lets every user read what is in it and create files there,
/// so the machine-wide directory has to drop the permissions it inherits.
#[cfg(windows)]
fn restrict_to_administrators(dir: &Path) -> Result<()> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let output = crate::util::background_command(PathBuf::from(root).join("System32\\icacls.exe"))
        .arg(dir)
        .args(["/inheritance:r", "/grant:r"])
        // Well-known SIDs, since the names are translated: SYSTEM, Administrators.
        .args(["*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F"])
        .output()
        .path_context("restrict access to", dir)?;
    if output.status.success() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "could not restrict {} to administrators: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

/// On Unix the system directories are already writable by root only.
#[cfg(not(windows))]
fn restrict_to_administrators(_dir: &Path) -> Result<()> {
    Ok(())
}

fn config_dir() -> Result<PathBuf> {
    let missing_home =
        || Error::Config("cannot locate a home directory for the config file".into());

    if cfg!(windows) {
        let base = std::env::var_os("APPDATA").ok_or_else(missing_home)?;
        Ok(PathBuf::from(base).join("EasyBackup"))
    } else if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").ok_or_else(missing_home)?;
        Ok(PathBuf::from(home).join("Library/Application Support/EasyBackup"))
    } else {
        match std::env::var_os("XDG_CONFIG_HOME") {
            Some(base) if !base.is_empty() => Ok(PathBuf::from(base).join("easybackup")),
            _ => {
                let home = std::env::var_os("HOME").ok_or_else(missing_home)?;
                Ok(PathBuf::from(home).join(".config/easybackup"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_through_json() {
        let config = ClientConfig {
            server: Some("https://backup.lan".into()),
            token: Some("secret".into()),
            repo: Some("laptop".into()),
            excludes: vec!["*.tmp".into()],
            fingerprint: Some("ab".repeat(32)),
            allow_http: false,
            jobs: vec![BackupJob::new("docs", "/home/me/docs", "daily 02:00".parse().unwrap())],
        };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<ClientConfig>(&json).unwrap(), config);
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated() {
        let config: ClientConfig = serde_json::from_str(r#"{"server":"http://a"}"#).unwrap();
        assert_eq!(config.server.as_deref(), Some("http://a"));
        assert!(config.token.is_none());
        assert!(config.excludes.is_empty());
    }

    #[test]
    fn saving_replaces_the_file_and_keeps_it_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.json");
        let mut config = ClientConfig { token: Some("one".into()), ..ClientConfig::default() };
        config.save_to(&path).unwrap();
        config.token = Some("two".into());
        config.save_to(&path).unwrap();
        assert_eq!(ClientConfig::stored_at(&path).unwrap(), config);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn checking_for_write_access_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.json");
        ClientConfig::check_writable(&path).unwrap();
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 0);
        // A file where the directory should be.
        std::fs::write(dir.path().join("file"), b"").unwrap();
        assert!(ClientConfig::check_writable(&dir.path().join("file/config.json")).is_err());
    }

    #[test]
    fn a_pinned_certificate_does_not_follow_to_another_server() {
        let mut config = ClientConfig {
            server: Some("https://a:8787".into()),
            fingerprint: Some("ab".repeat(32)),
            ..ClientConfig::default()
        };
        config.set_server("https://a:8787/");
        assert!(config.fingerprint.is_some());
        config.set_server("https://b:8787");
        assert!(config.fingerprint.is_none());
    }

    #[test]
    fn job_names_are_unique_and_paths_absolute() {
        let schedule: Schedule = "hourly".parse().unwrap();
        let root = std::env::temp_dir();
        let mut config = ClientConfig::default();
        config.add_job(BackupJob::new("docs", &root, schedule.clone())).unwrap();
        assert!(config.add_job(BackupJob::new("docs", &root, schedule.clone())).is_err());
        assert!(config.add_job(BackupJob::new("rel", "docs", schedule.clone())).is_err());
        assert!(config.add_job(BackupJob::new("a b", &root, schedule)).is_err());
        config.remove_job("docs").unwrap();
        assert!(config.jobs.is_empty() && config.remove_job("docs").is_err());
    }

    #[test]
    fn resolve_repo_prefers_the_explicit_name() {
        let config = ClientConfig { repo: Some("default".into()), ..ClientConfig::default() };
        assert_eq!(config.resolve_repo(Some("other")).unwrap(), "other");
        assert_eq!(config.resolve_repo(None).unwrap(), "default");
        assert!(ClientConfig::default().resolve_repo(None).is_err());
        assert!(config.resolve_repo(Some("../escape")).is_err());
    }
}
