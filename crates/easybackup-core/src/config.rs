//! Client-side configuration: where the server is and how to authenticate.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::client::Client;
use crate::error::{Error, IoContext, Result};

/// Overrides the config file location entirely.
pub const CONFIG_PATH_ENV: &str = "EASYBACKUP_CONFIG";
pub const SERVER_ENV: &str = "EASYBACKUP_SERVER";
pub const TOKEN_ENV: &str = "EASYBACKUP_TOKEN";
pub const REPO_ENV: &str = "EASYBACKUP_REPO";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    /// Base URL of the server, e.g. `https://backup.lan:8787`.
    pub server: Option<String>,
    /// Access token, sent as a bearer token.
    pub token: Option<String>,
    /// Repository to use when a command does not name one.
    pub repo: Option<String>,
    /// Glob patterns excluded from every backup from this machine.
    pub excludes: Vec<String>,
}

impl ClientConfig {
    /// Loads the config file, then lets environment variables override it.
    /// A missing file is not an error — it just means nothing is configured yet.
    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        let mut config = if path.exists() { Self::load_from(&path)? } else { Self::default() };
        config.apply_env();
        Ok(config)
    }

    pub fn load_from(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).path_context("read the config file", path)?;
        serde_json::from_str(&text).map_err(|e| {
            Error::Config(format!("{} is not valid EasyBackup config: {e}", path.display()))
        })
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).path_context("create the config directory", parent)?;
        }
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        std::fs::write(&path, json).path_context("write the config file", &path)?;
        restrict_permissions(&path)?;
        Ok(())
    }

    /// Where the config file lives on this platform.
    pub fn path() -> Result<PathBuf> {
        if let Some(explicit) = std::env::var_os(CONFIG_PATH_ENV) {
            return Ok(PathBuf::from(explicit));
        }
        Ok(config_dir()?.join("config.json"))
    }

    fn apply_env(&mut self) {
        if let Ok(server) = std::env::var(SERVER_ENV) {
            self.server = Some(server);
        }
        if let Ok(token) = std::env::var(TOKEN_ENV) {
            self.token = Some(token);
        }
        if let Ok(repo) = std::env::var(REPO_ENV) {
            self.repo = Some(repo);
        }
    }

    /// Builds a client, or explains what is still missing.
    pub fn client(&self) -> Result<Client> {
        let server = self.server.as_deref().ok_or_else(|| {
            Error::Config(
                "no server configured — run `easybackup config set --server <url>` or set \
                 EASYBACKUP_SERVER"
                    .into(),
            )
        })?;
        Client::new(server, self.token.clone())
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

/// The config file holds an access token, so keep it to the owner on Unix.
#[cfg(unix)]
fn restrict_permissions(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let permissions = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(path, permissions).path_context("secure the config file", path)
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &std::path::Path) -> Result<()> {
    Ok(())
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
    fn resolve_repo_prefers_the_explicit_name() {
        let config = ClientConfig { repo: Some("default".into()), ..ClientConfig::default() };
        assert_eq!(config.resolve_repo(Some("other")).unwrap(), "other");
        assert_eq!(config.resolve_repo(None).unwrap(), "default");
        assert!(ClientConfig::default().resolve_repo(None).is_err());
        assert!(config.resolve_repo(Some("../escape")).is_err());
    }
}
