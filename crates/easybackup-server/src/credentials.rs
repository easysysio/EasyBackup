//! Who may use this server: people with passwords, machines with tokens.
//!
//! Both live in `<data>/auth/credentials.json`. The server and the
//! `easybackup-server user` and `client` commands share that file, so a change
//! made with either one takes effect immediately, without a restart. Neither
//! passwords nor tokens are in it, only their hashes.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use easybackup_core::manifest::validate_repo_name;
use serde::{Deserialize, Serialize};

pub const MIN_PASSWORD_CHARS: usize = 10;
/// Long enough for any passphrase, short enough not to be a way to waste CPU.
const MAX_PASSWORD_BYTES: usize = 1024;

/// Two, because a daily backup may take longer, or start later, than the day
/// before.
const LATE_AFTER_DAYS: u32 = 2;
const MAX_LATE_AFTER_DAYS: u32 = 1000;

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0} already exists")]
    Exists(String),
    #[error("this server has already been set up")]
    AlreadySetUp,
    #[error("{0} was not found")]
    NotFound(String),
    #[error("could not use {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

type Result<T> = std::result::Result<T, CredentialError>;

/// A person.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    /// Argon2id, in the standard `$argon2id$...` form that includes the salt.
    pub password_hash: String,
    /// Administrators see and do everything. Others add machines, and see only
    /// their own. Accounts from before the distinction could do it all.
    #[serde(default = "yes")]
    pub admin: bool,
    pub created_at: String,
}

fn yes() -> bool {
    true
}

/// A machine that stores backups in one repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientRecord {
    pub name: String,
    pub repo: String,
    /// BLAKE3 of the token. Tokens are random, so they need no slow hash.
    pub token_hash: String,
    pub created_at: String,
    /// After how many days without a backup it is late; never, if zero.
    #[serde(default = "late_after_days")]
    pub late_after_days: u32,
}

fn late_after_days() -> u32 {
    LATE_AFTER_DAYS
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Credentials {
    pub users: Vec<User>,
    pub clients: Vec<ClientRecord>,
    /// Whose each repository is, by user name. One that is not listed is for
    /// administrators only. This outlives the clients: somebody who revokes a
    /// machine keeps its backups.
    pub owners: BTreeMap<String, String>,
}

/// Names that lead to the same directory on some system are one name: macOS
/// and Windows ignore case, and Windows also ignores dots at the end.
fn same_repo(a: &str, b: &str) -> bool {
    a.trim_end_matches('.').eq_ignore_ascii_case(b.trim_end_matches('.'))
}

impl Credentials {
    pub fn is_empty(&self) -> bool {
        self.users.is_empty() && self.clients.is_empty()
    }

    /// Names are found whatever their case, so `Yariv` and `yariv` are one person.
    pub fn user(&self, name: &str) -> Option<&User> {
        self.users.iter().find(|user| user.name.eq_ignore_ascii_case(name))
    }

    pub fn owner(&self, repo: &str) -> Option<&str> {
        self.owners.get(repo).map(String::as_str)
    }

    /// The repositories that belong to a user.
    pub fn repos_of(&self, user: &str) -> Vec<String> {
        let own = self.owners.iter().filter(|(_, owner)| *owner == user);
        own.map(|(repo, _)| repo.clone()).collect()
    }

    /// Whether anybody has laid claim to a name for a repository.
    fn is_claimed(&self, repo: &str) -> bool {
        self.owners.keys().any(|known| same_repo(known, repo))
            || self.clients.iter().any(|client| same_repo(&client.repo, repo))
    }
}

/// Changes whenever the file is replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    length: u64,
    #[cfg(unix)]
    inode: u64,
}

#[derive(Debug)]
pub struct CredentialStore {
    dir: PathBuf,
    cache: Mutex<Option<(Stamp, Arc<Credentials>)>>,
}

impl CredentialStore {
    /// Credentials for the server whose data directory is `data`.
    pub fn new(data: &Path) -> Self {
        Self { dir: data.join("auth"), cache: Mutex::new(None) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self) -> PathBuf {
        self.dir.join("credentials.json")
    }

    /// The current credentials, re-read only when the file has changed.
    ///
    /// A file that cannot be read is an error, not an empty list: callers must
    /// then refuse everyone rather than guess.
    pub fn current(&self) -> Result<Arc<Credentials>> {
        let path = self.path();
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = match std::fs::metadata(&path) {
            Ok(metadata) => Stamp {
                modified: metadata.modified().ok(),
                length: metadata.len(),
                #[cfg(unix)]
                inode: std::os::unix::fs::MetadataExt::ino(&metadata),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *cache = None;
                return Ok(Arc::default());
            }
            Err(source) => return Err(io(&path)(source)),
        };
        if let Some((known, credentials)) = &*cache
            && *known == stamp
        {
            return Ok(credentials.clone());
        }
        let bytes = std::fs::read(&path).map_err(io(&path))?;
        let credentials: Arc<Credentials> =
            Arc::new(serde_json::from_slice(&bytes).map_err(|e| io(&path)(e.into()))?);
        *cache = Some((stamp, credentials.clone()));
        Ok(credentials)
    }

    /// Changes the file, one writer at a time across processes.
    fn update<T>(&self, change: impl FnOnce(&mut Credentials) -> Result<T>) -> Result<T> {
        let path = self.path();
        let data = self.dir.parent().unwrap_or(&self.dir).to_path_buf();
        std::fs::create_dir_all(&self.dir).map_err(io(&self.dir))?;
        own_like(&self.dir, &data).map_err(io(&self.dir))?;

        let lock_path = self.dir.join("lock");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .and_then(|file| file.lock().map(|()| file))
            .map_err(io(&lock_path))?;
        own_like(&lock_path, &data).map_err(io(&lock_path))?;

        let mut credentials = (*self.current()?).clone();
        let result = change(&mut credentials)?;

        let json = serde_json::to_vec_pretty(&credentials).map_err(|e| io(&path)(e.into()))?;
        let staged = self.dir.join("credentials.new");
        easybackup_core::util::write_private(&staged, &json)
            .and_then(|()| own_like(&staged, &data))
            .and_then(|()| std::fs::rename(&staged, &path))
            .map_err(io(&path))?;
        drop(lock);
        Ok(result)
    }

    /// Adds an account. The first one is always an administrator, since nobody
    /// else could manage the server. Returns the account as created.
    pub fn add_user(&self, name: &str, password: &str, admin: bool) -> Result<User> {
        self.insert_user(name, password, admin, false)
    }

    /// Adds the first account, an administrator; fails if the server is in use.
    pub fn add_first_user(&self, name: &str, password: &str) -> Result<User> {
        self.insert_user(name, password, true, true)
    }

    fn insert_user(
        &self,
        name: &str,
        password: &str,
        admin: bool,
        only_as_first: bool,
    ) -> Result<User> {
        validate_name("user name", name)?;
        let password_hash = hash_password(password)?;
        self.update(|credentials| {
            // Checked under the lock, so that only one of two attempts succeeds.
            if only_as_first && !credentials.is_empty() {
                return Err(CredentialError::AlreadySetUp);
            }
            if credentials.user(name).is_some() {
                return Err(CredentialError::Exists(format!("user `{name}`")));
            }
            let user = User {
                name: name.to_string(),
                password_hash,
                admin: admin || credentials.users.is_empty(),
                created_at: easybackup_core::util::now_rfc3339(),
            };
            credentials.users.push(user.clone());
            Ok(user)
        })
    }

    pub fn set_password(&self, name: &str, password: &str) -> Result<()> {
        let password_hash = hash_password(password)?;
        self.update(|credentials| {
            let user = credentials
                .users
                .iter_mut()
                .find(|user| user.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| CredentialError::NotFound(format!("user `{name}`")))?;
            user.password_hash = password_hash;
            Ok(())
        })
    }

    pub fn remove_user(&self, name: &str) -> Result<()> {
        self.update(|credentials| {
            if credentials.user(name).is_none() {
                return Err(CredentialError::NotFound(format!("user `{name}`")));
            }
            credentials.users.retain(|user| !user.name.eq_ignore_ascii_case(name));
            // The next person with this name must not find these backups.
            credentials.owners.retain(|_, owner| !owner.eq_ignore_ascii_case(name));
            if !credentials.users.iter().any(|user| user.admin) {
                return Err(CredentialError::Invalid(format!(
                    "`{name}` is the only administrator; add another one first"
                )));
            }
            Ok(())
        })
    }

    /// Adds a client and returns it with its token, which is not kept anywhere.
    /// It may use any repository; a new one goes to `owner`.
    pub fn add_client(
        &self,
        name: &str,
        repo: &str,
        owner: Option<&str>,
    ) -> Result<(ClientRecord, String)> {
        self.insert_client(name, repo, owner, |_| Ok(()))
    }

    /// Adds a client for somebody who is not an administrator. That only works
    /// for a repository of their own or a new one: a client can read all of its
    /// repository. `has_backups` says whether the server already stores the
    /// repository, which may be from before there were owners.
    pub fn add_own_client(
        &self,
        name: &str,
        repo: &str,
        user: &str,
        has_backups: bool,
    ) -> Result<(ClientRecord, String)> {
        self.insert_client(name, repo, Some(user), |credentials| {
            if credentials.owner(repo) != Some(user)
                && (has_backups || credentials.is_claimed(repo))
            {
                return Err(CredentialError::Exists(format!("repository `{repo}`")));
            }
            Ok(())
        })
    }

    fn insert_client(
        &self,
        name: &str,
        repo: &str,
        owner: Option<&str>,
        allowed: impl FnOnce(&Credentials) -> Result<()>,
    ) -> Result<(ClientRecord, String)> {
        validate_name("client name", name)?;
        validate_repo_name(repo).map_err(|e| CredentialError::Invalid(e.to_string()))?;
        let token =
            crate::auth::generate_token().map_err(|source| io(Path::new("the token"))(source))?;
        let record = ClientRecord {
            name: name.to_string(),
            repo: repo.to_string(),
            token_hash: hash_token(&token),
            created_at: easybackup_core::util::now_rfc3339(),
            late_after_days: LATE_AFTER_DAYS,
        };
        self.update(|credentials| {
            if credentials.clients.iter().any(|c| c.name.eq_ignore_ascii_case(name)) {
                return Err(CredentialError::Exists(format!("client `{name}`")));
            }
            allowed(credentials)?;
            if let Some(owner) = owner {
                let owner = existing_user(credentials, owner)?;
                credentials.owners.entry(repo.to_string()).or_insert(owner);
            }
            credentials.clients.push(record.clone());
            Ok(())
        })?;
        Ok((record, token))
    }

    /// Hands a repository over to somebody, or to nobody but administrators.
    pub fn set_owner(&self, repo: &str, owner: Option<&str>) -> Result<()> {
        validate_repo_name(repo).map_err(|e| CredentialError::Invalid(e.to_string()))?;
        self.update(|credentials| {
            match owner {
                Some(owner) => {
                    let owner = existing_user(credentials, owner)?;
                    credentials.owners.insert(repo.to_string(), owner);
                }
                None => drop(credentials.owners.remove(repo)),
            }
            Ok(())
        })
    }

    /// Sets after how many days without a backup a client is late; never, if zero.
    pub fn set_late_after(&self, name: &str, days: u32) -> Result<()> {
        if days > MAX_LATE_AFTER_DAYS {
            return Err(CredentialError::Invalid(format!(
                "choose at most {MAX_LATE_AFTER_DAYS} days, or 0 to not check"
            )));
        }
        self.update(|credentials| {
            let client = credentials
                .clients
                .iter_mut()
                .find(|client| client.name == name)
                .ok_or_else(|| CredentialError::NotFound(format!("client `{name}`")))?;
            client.late_after_days = days;
            Ok(())
        })
    }

    pub fn remove_client(&self, name: &str) -> Result<()> {
        self.update(|credentials| {
            let before = credentials.clients.len();
            credentials.clients.retain(|client| client.name != name);
            if credentials.clients.len() == before {
                return Err(CredentialError::NotFound(format!("client `{name}`")));
            }
            Ok(())
        })
    }
}

/// The user's name as they spell it.
fn existing_user(credentials: &Credentials, name: &str) -> Result<String> {
    let user = credentials.user(name);
    user.map(|user| user.name.clone())
        .ok_or_else(|| CredentialError::NotFound(format!("user `{name}`")))
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> CredentialError {
    let path = path.display().to_string();
    move |source| CredentialError::Io { path, source }
}

/// Names appear in logs, URLs and shell commands, so keep them plain.
fn validate_name(what: &str, name: &str) -> Result<()> {
    let valid = (1..=64).contains(&name.len())
        && !name.starts_with(['.', '-'])
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'));
    if valid {
        return Ok(());
    }
    Err(CredentialError::Invalid(format!(
        "{what} must be 1-64 letters, digits, '-', '_', '.' or '@', and not start with '.' or '-'"
    )))
}

pub fn hash_token(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

fn hash_password(password: &str) -> Result<String> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(CredentialError::Invalid(format!(
            "the password must have at least {MIN_PASSWORD_CHARS} characters"
        )));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(CredentialError::Invalid("the password is too long".into()));
    }
    let hash: PasswordHash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| CredentialError::Invalid(format!("could not hash the password: {e}")))?;
    Ok(hash.to_string())
}

/// Checks a password. Slow by design, so never call it on an async thread.
///
/// Without a user it does the same work against a throwaway hash, so that the
/// time taken does not reveal which names exist.
pub fn verify_password(user: Option<&User>, password: &str) -> bool {
    static NOBODY: std::sync::LazyLock<Option<String>> =
        std::sync::LazyLock::new(|| hash_password("nobody has this password").ok());

    if password.len() > MAX_PASSWORD_BYTES {
        return false;
    }
    let hash = match user {
        Some(user) => user.password_hash.as_str(),
        None => NOBODY.as_deref().unwrap_or_default(),
    };
    let matches = PasswordHash::new(hash)
        .is_ok_and(|hash| Argon2::default().verify_password(password.as_bytes(), &hash).is_ok());
    matches && user.is_some()
}

/// Gives a file the owner of the data directory, for when root runs the
/// management commands on behalf of a server that has its own account.
#[cfg(unix)]
pub(crate) fn own_like(path: &Path, reference: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, chown};
    let (have, want) = (std::fs::metadata(path)?, std::fs::metadata(reference)?);
    if have.uid() == want.uid() {
        return Ok(());
    }
    match chown(path, Some(want.uid()), Some(want.gid())) {
        // Only root can give files away. Anybody else is the server itself, or
        // works for it, in a directory that it may use but does not own.
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && have.uid() != 0 => {
            Ok(())
        }
        result => result,
    }
}

#[cfg(not(unix))]
pub(crate) fn own_like(_path: &Path, _reference: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "correct horse battery";

    /// A network share, say, or a directory shared through a group.
    #[cfg(unix)]
    #[test]
    fn a_data_directory_may_belong_to_somebody_else() {
        let file = tempfile::NamedTempFile::new().unwrap();
        // Root's, and tests do not run as root.
        own_like(file.path(), Path::new("/")).unwrap();
    }

    #[test]
    fn passwords_are_checked_and_never_stored() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.add_user("yariv", PASSWORD, true).unwrap();
        assert!(matches!(store.add_user("Yariv", PASSWORD, true), Err(CredentialError::Exists(_))));
        assert!(matches!(store.add_user("other", "short", true), Err(CredentialError::Invalid(_))));

        let credentials = store.current().unwrap();
        let user = credentials.user("YARIV");
        assert!(verify_password(user, PASSWORD));
        assert!(!verify_password(user, "wrong horse battery"));
        assert!(!verify_password(None, PASSWORD));
        assert!(!verify_password(None, "nobody has this password"));

        let file = std::fs::read_to_string(store.path()).unwrap();
        assert!(!file.contains(PASSWORD) && file.contains("$argon2id$"), "{file}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn there_is_always_an_administrator() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        assert!(store.add_user("admin", PASSWORD, false).unwrap().admin, "the first one is");
        assert!(!store.add_user("dana", PASSWORD, false).unwrap().admin);
        assert!(matches!(store.remove_user("admin"), Err(CredentialError::Invalid(_))));
        assert_eq!(store.current().unwrap().users.len(), 2);

        store.add_user("second", PASSWORD, true).unwrap();
        store.remove_user("admin").unwrap();
    }

    #[test]
    fn accounts_from_before_roles_stay_administrators() {
        let old = r#"{"users":[{"name":"yariv","password_hash":"x","created_at":"y"}]}"#;
        assert!(serde_json::from_str::<Credentials>(old).unwrap().users[0].admin);
    }

    #[test]
    fn changes_made_by_another_process_are_seen_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let server = CredentialStore::new(dir.path());
        let command = CredentialStore::new(dir.path());
        assert!(server.current().unwrap().is_empty());

        let (_, token) = command.add_client("laptop", "laptop", None).unwrap();
        assert_eq!(server.current().unwrap().clients[0].token_hash, hash_token(&token));
        assert!(!std::fs::read_to_string(server.path()).unwrap().contains(&token));
        command.remove_client("laptop").unwrap();
        assert!(server.current().unwrap().is_empty());
    }

    #[test]
    fn unreadable_credentials_are_an_error_not_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.add_client("laptop", "laptop", None).unwrap();
        std::fs::write(store.path(), b"{ damaged").unwrap();
        assert!(store.current().is_err());
        assert!(store.add_client("web1", "web1", None).is_err(), "must not overwrite it either");
    }

    #[test]
    fn names_stay_plain() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        for bad in ["", "a b", "../x", "-x", ".x", "a/b", "a\nb"] {
            assert!(store.add_client(bad, "repo", None).is_err(), "{bad:?} should be rejected");
        }
        assert!(store.add_client("ok", "../repo", None).is_err());
    }

    #[test]
    fn nobody_can_claim_a_repository_that_is_not_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        for (name, admin) in [("admin", true), ("anna", false), ("bob", false)] {
            store.add_user(name, "correct horse battery", admin).unwrap();
        }
        let add =
            |name: &str, repo: &str, user: &str| store.add_own_client(name, repo, user, false);
        add("laptop", "laptop", "anna").unwrap();
        store.add_client("web1", "web1", None).unwrap();

        // Neither by its name nor by one that is the same directory somewhere.
        for repo in ["laptop", "LAPTOP", "laptop.", "web1", "Web1"] {
            let refused = add("bobs", repo, "bob");
            assert!(matches!(refused, Err(CredentialError::Exists(_))), "{repo}");
        }
        let stored = store.add_own_client("bobs", "older", "bob", true);
        assert!(matches!(stored, Err(CredentialError::Exists(_))), "it has backups already");
        assert_eq!(store.current().unwrap().repos_of("bob"), Vec::<String>::new());

        // One's own can be used again, also after revoking the machine.
        store.remove_client("laptop").unwrap();
        assert!(add("bobs", "laptop", "bob").is_err(), "anna keeps the backups");
        store.add_own_client("laptop", "laptop", "anna", true).unwrap();
        // An administrator helping out does not take it away.
        store.add_client("laptop2", "laptop", Some("admin")).unwrap();
        assert_eq!(store.current().unwrap().owner("laptop"), Some("anna"));
    }

    #[test]
    fn a_new_user_does_not_inherit_from_an_old_one_of_that_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::new(dir.path());
        store.add_user("admin", "correct horse battery", true).unwrap();
        store.add_user("anna", "correct horse battery", false).unwrap();
        store.add_own_client("laptop", "laptop", "anna", false).unwrap();
        store.remove_user("Anna").unwrap();
        store.add_user("anna", "correct horse battery", false).unwrap();
        assert!(store.current().unwrap().repos_of("anna").is_empty());
        assert!(store.add_own_client("other", "laptop", "anna", false).is_err());

        store.set_owner("laptop", Some("ANNA")).unwrap();
        assert_eq!(store.current().unwrap().repos_of("anna"), ["laptop"]);
        assert!(store.set_owner("laptop", Some("nobody")).is_err());
        store.set_owner("laptop", None).unwrap();
        assert_eq!(store.current().unwrap().owner("laptop"), None);
    }
}
