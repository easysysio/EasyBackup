//! Deciding who is asking, and what they may do.
//!
//! - **Machines** send a bearer token that belongs to one client and gives
//!   access to one repository: enough to back up and restore, not to delete.
//! - **People** sign in to the web interface with a name and password, and get
//!   a session cookie. Administrators manage the server and see everything;
//!   everybody else adds machines of their own, and sees only those.
//! - **Full-access tokens** are given to the server at startup, for scripts.
//!
//! What each may do is decided from the [`Principal`] and nowhere else.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, Method, header};
use easybackup_core::protocol::{ClientInfo, Identity, IdentityKind};
use jiff::Timestamp;

use crate::credentials::{
    CredentialError, CredentialStore, Credentials, User, hash_token, verify_password,
};

/// The session cookie's name.
pub const SESSION_COOKIE: &str = "easybackup_session";
/// Sent by the web interface with every change it makes. Another web site can
/// make a browser send the cookie along, but cannot add this header.
pub const CSRF_HEADER: &str = "x-easybackup";

/// A session ends after this long without use...
const SESSION_IDLE: Duration = Duration::from_secs(2 * 60 * 60);
/// ...and after this long in any case.
const SESSION_MAX: Duration = Duration::from_secs(12 * 60 * 60);

/// Sign-in attempts allowed from one address in each window.
const MAX_ATTEMPTS: u32 = 10;
const ATTEMPT_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Checking a password takes a lot of memory and CPU; do few at once.
const PARALLEL_CHECKS: usize = 2;

/// How often a client's "last seen" time is written to disk.
const LAST_SEEN_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Whoever is making a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// Anyone at all, on a server deliberately run without authentication.
    Anonymous,
    /// Holder of a full-access token.
    Token,
    User {
        name: String,
        admin: bool,
        /// The repositories that belong to them.
        repos: Vec<String>,
    },
    Client {
        name: String,
        repo: String,
    },
}

impl Principal {
    pub fn user(user: &User, credentials: &Credentials) -> Self {
        Principal::User {
            name: user.name.clone(),
            admin: user.admin,
            repos: credentials.repos_of(&user.name),
        }
    }

    pub fn is_admin(&self) -> bool {
        match self {
            Principal::Anonymous | Principal::Token => true,
            Principal::User { admin, .. } => *admin,
            Principal::Client { .. } => false,
        }
    }

    /// The one repository a client belongs to.
    fn repo(&self) -> Option<&str> {
        match self {
            Principal::Client { repo, .. } => Some(repo),
            _ => None,
        }
    }

    /// Whether this principal may know about a repository and read it.
    pub fn may_use(&self, repo: &str) -> bool {
        match self {
            Principal::Client { repo: own, .. } => own == repo,
            Principal::User { admin: false, repos, .. } => repos.iter().any(|own| own == repo),
            Principal::User { admin: true, .. } | Principal::Anonymous | Principal::Token => true,
        }
    }

    pub fn identity(&self) -> Identity {
        let (kind, name) = match self {
            Principal::Anonymous => (IdentityKind::Anonymous, None),
            Principal::Token => (IdentityKind::Token, None),
            Principal::User { name, .. } => (IdentityKind::User, Some(name.clone())),
            Principal::Client { name, .. } => (IdentityKind::Client, Some(name.clone())),
        };
        Identity { kind, name, repo: self.repo().map(str::to_string), admin: self.is_admin() }
    }
}

impl std::fmt::Display for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Principal::Anonymous => f.write_str("anonymous"),
            Principal::Token => f.write_str("full-access token"),
            Principal::User { name, .. } => write!(f, "user {name}"),
            Principal::Client { name, .. } => write!(f, "client {name}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing valid was presented.
    Unauthenticated,
    /// A session was used without [`CSRF_HEADER`].
    Forged,
    /// The credentials could not be read, so nobody can be let in.
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SignInError {
    WrongPassword,
    TooManyAttempts { retry_after: Duration },
    Unavailable,
}

struct Session {
    user: String,
    /// The user's password hash at sign-in: changing the password, or removing
    /// the user, ends the session.
    password_hash: String,
    started: Instant,
    used: Instant,
}

impl Session {
    fn is_live(&self, now: Instant) -> bool {
        now.duration_since(self.started) < SESSION_MAX
            && now.duration_since(self.used) < SESSION_IDLE
    }
}

struct Attempts {
    count: u32,
    since: Instant,
}

#[derive(Default)]
struct LastSeen {
    times: HashMap<String, Timestamp>,
    written: Option<Instant>,
}

pub struct Auth {
    pub credentials: CredentialStore,
    full_access: Vec<[u8; 32]>,
    allow_anonymous: bool,
    sessions: Mutex<HashMap<String, Session>>,
    attempts: Mutex<HashMap<IpAddr, Attempts>>,
    /// Where the backups are.
    repos: PathBuf,
    checks: tokio::sync::Semaphore,
    last_seen: Mutex<LastSeen>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Auth {
    /// `full_access` tokens may do anything. `allow_anonymous` only has an
    /// effect while nobody has any credentials at all: adding the first user
    /// or client closes the server.
    pub fn new(
        data: &Path,
        full_access: impl IntoIterator<Item = String>,
        allow_anonymous: bool,
    ) -> Self {
        let credentials = CredentialStore::new(data);
        let times = std::fs::read(credentials.dir().join("last-seen.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            credentials,
            full_access: full_access
                .into_iter()
                .map(|token| *blake3::hash(token.trim().as_bytes()).as_bytes())
                .collect(),
            allow_anonymous,
            sessions: Mutex::default(),
            attempts: Mutex::default(),
            repos: data.join("repos"),
            checks: tokio::sync::Semaphore::new(PARALLEL_CHECKS),
            last_seen: Mutex::new(LastSeen { times, written: None }),
        }
    }

    /// True when anyone may do anything.
    pub fn is_open(&self) -> bool {
        self.allow_anonymous
            && self.full_access.is_empty()
            && self.credentials.current().is_ok_and(|credentials| credentials.is_empty())
    }

    /// True on a new server, where whoever comes first creates the administrator
    /// account. Once anybody has a user, client or token, or there are backups,
    /// it is in use, and must not be there for the taking.
    pub fn needs_setup(&self) -> bool {
        self.is_nobodys() && !self.has_backups()
    }

    /// True when there are backups and nobody who can get at them. Then the
    /// first account has to be made on the server itself.
    pub fn is_orphaned(&self) -> bool {
        self.is_nobodys() && self.has_backups()
    }

    fn has_backups(&self) -> bool {
        match std::fs::read_dir(&self.repos) {
            Ok(entries) => entries.flatten().any(|entry| entry.path().is_dir()),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        }
    }

    fn is_nobodys(&self) -> bool {
        !self.allow_anonymous
            && self.full_access.is_empty()
            && self.credentials.current().is_ok_and(|credentials| credentials.is_empty())
    }

    /// Works out who sent a request.
    pub fn authenticate(
        self: &Arc<Self>,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<Principal, Refusal> {
        if self.is_open() {
            return Ok(Principal::Anonymous);
        }
        // An explicit token decides on its own; a cookie never rescues a bad one.
        if let Some(value) = headers.get(header::AUTHORIZATION) {
            let token =
                value.to_str().ok().and_then(bearer_token).ok_or(Refusal::Unauthenticated)?;
            return self.check_token(token);
        }
        let session = session_cookie(headers).ok_or(Refusal::Unauthenticated)?;
        let principal = self.check_session(session)?;
        if !matches!(*method, Method::GET | Method::HEAD) && !headers.contains_key(CSRF_HEADER) {
            return Err(Refusal::Forged);
        }
        Ok(principal)
    }

    fn check_token(self: &Arc<Self>, token: &str) -> Result<Principal, Refusal> {
        let hash = blake3::hash(token.as_bytes());
        // Hashes are compared, never tokens, so timing gives nothing useful away.
        if self.full_access.iter().any(|known| blake3::Hash::from(*known) == hash) {
            return Ok(Principal::Token);
        }
        let credentials = self.credentials.current().map_err(unavailable)?;
        let client = credentials
            .clients
            .iter()
            .find(|client| blake3::Hash::from_hex(&client.token_hash).is_ok_and(|h| h == hash))
            .ok_or(Refusal::Unauthenticated)?;
        self.note_seen(&client.name);
        Ok(Principal::Client { name: client.name.clone(), repo: client.repo.clone() })
    }

    fn check_session(&self, token: &str) -> Result<Principal, Refusal> {
        let credentials = self.credentials.current().map_err(unavailable)?;
        let now = Instant::now();
        let key = hash_token(token);
        let mut sessions = locked(&self.sessions);
        let session = sessions.get_mut(&key).ok_or(Refusal::Unauthenticated)?;
        let user = credentials
            .user(&session.user)
            .filter(|user| user.password_hash == session.password_hash && session.is_live(now));
        let Some(user) = user else {
            sessions.remove(&key);
            return Err(Refusal::Unauthenticated);
        };
        session.used = now;
        Ok(Principal::user(user, &credentials))
    }

    /// Checks a name and password, and starts a session. Returns its token.
    pub async fn sign_in(
        self: &Arc<Self>,
        address: IpAddr,
        name: &str,
        password: String,
    ) -> Result<(String, Principal), SignInError> {
        let user = self.check_password(address, name, password).await?;
        self.start_session(user)
    }

    /// Checks a name and password, within the limit on attempts.
    pub async fn check_password(
        self: &Arc<Self>,
        address: IpAddr,
        name: &str,
        password: String,
    ) -> Result<User, SignInError> {
        // Counted before checking, so that parallel guesses all count.
        self.count_attempt(address, Instant::now())?;

        let credentials = self.credentials.current().map_err(|_| SignInError::Unavailable)?;
        let user = credentials.user(name).cloned();
        let permit = self.checks.acquire().await.map_err(|_| SignInError::Unavailable)?;
        let (user, correct) = tokio::task::spawn_blocking(move || {
            let correct = verify_password(user.as_ref(), &password);
            (user, correct)
        })
        .await
        .map_err(|_| SignInError::Unavailable)?;
        drop(permit);

        let user = user.filter(|_| correct).ok_or(SignInError::WrongPassword)?;
        // Only this one did not count: somebody with an account must not get
        // endless attempts at another by signing in as themselves in between.
        if let Some(attempts) = locked(&self.attempts).get_mut(&attempt_key(address)) {
            attempts.count = attempts.count.saturating_sub(1);
        }
        Ok(user)
    }

    /// Starts a session for somebody whose password has just been checked.
    pub fn start_session(&self, user: User) -> Result<(String, Principal), SignInError> {
        let token = generate_token().map_err(|_| SignInError::Unavailable)?;
        let credentials = self.credentials.current().map_err(|_| SignInError::Unavailable)?;
        let principal = Principal::user(&user, &credentials);
        let now = Instant::now();
        let mut sessions = locked(&self.sessions);
        sessions.retain(|_, session| session.is_live(now));
        sessions.insert(
            hash_token(&token),
            Session { user: user.name, password_hash: user.password_hash, started: now, used: now },
        );
        Ok((token, principal))
    }

    pub fn sign_out(&self, headers: &HeaderMap) {
        if let Some(token) = session_cookie(headers) {
            locked(&self.sessions).remove(&hash_token(token));
        }
    }

    fn count_attempt(&self, address: IpAddr, now: Instant) -> Result<(), SignInError> {
        let mut attempts = locked(&self.attempts);
        attempts.retain(|_, entry| now.duration_since(entry.since) < ATTEMPT_WINDOW);
        let entry =
            attempts.entry(attempt_key(address)).or_insert(Attempts { count: 0, since: now });
        if entry.count >= MAX_ATTEMPTS {
            let retry_after = ATTEMPT_WINDOW.saturating_sub(now.duration_since(entry.since));
            return Err(SignInError::TooManyAttempts { retry_after });
        }
        entry.count += 1;
        Ok(())
    }

    /// Clients with when they last talked to the server.
    pub fn clients(&self) -> Result<Vec<ClientInfo>, CredentialError> {
        let credentials = self.credentials.current()?;
        let last_seen = locked(&self.last_seen);
        Ok(credentials
            .clients
            .iter()
            .map(|client| ClientInfo {
                name: client.name.clone(),
                repo: client.repo.clone(),
                owner: credentials.owner(&client.repo).map(str::to_string),
                created_at: client.created_at.clone(),
                last_seen: last_seen
                    .times
                    .get(&client.name)
                    // A new client may reuse the name of a removed one.
                    .filter(|seen| {
                        client.created_at.parse::<Timestamp>().is_ok_and(|made| **seen >= made)
                    })
                    .map(ToString::to_string),
                late_after_days: client.late_after_days,
                // Known to the storage, not to the credentials.
                last_backup: None,
                late: false,
            })
            .collect())
    }

    fn note_seen(self: &Arc<Self>, client: &str) {
        let now = Instant::now();
        let mut last_seen = locked(&self.last_seen);
        let first = last_seen.times.insert(client.to_string(), Timestamp::now()).is_none();
        let recent = last_seen
            .written
            .is_some_and(|written| now.duration_since(written) < LAST_SEEN_INTERVAL);
        if recent && !first {
            return;
        }
        last_seen.written = Some(now);
        let path = self.credentials.dir().join("last-seen.json");
        let Ok(json) = serde_json::to_vec(&last_seen.times) else { return };
        drop(last_seen);
        // Only for display, so a failure is worth a log line and nothing more.
        let write = move || {
            if let Err(error) = easybackup_core::util::write_private(&path, &json) {
                tracing::warn!(%error, "could not record when clients were last seen");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(write)),
            Err(_) => write(),
        }
    }
}

fn unavailable(error: CredentialError) -> Refusal {
    tracing::error!(%error, "refusing everyone: the credentials cannot be read");
    Refusal::Unavailable
}

/// One household or server usually has a whole IPv6 /64 to itself.
fn attempt_key(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) >> 64 << 64).into()),
        v4 => v4,
    }
}

fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, value) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("Bearer").then(|| value.trim())
}

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value)
}

/// A fresh token with 256 bits of entropy.
pub fn generate_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| std::io::Error::other(format!("no source of randomness: {e}")))?;
    Ok(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "correct horse battery";

    fn auth(tokens: &[&str], allow_anonymous: bool) -> (tempfile::TempDir, Arc<Auth>) {
        let dir = tempfile::tempdir().unwrap();
        let tokens = tokens.iter().map(|token| token.to_string());
        let auth = Arc::new(Auth::new(dir.path(), tokens, allow_anonymous));
        (dir, auth)
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap())).collect()
    }

    fn with_token(auth: &Arc<Auth>, value: &str) -> Result<Principal, Refusal> {
        auth.authenticate(&Method::GET, &headers(&[("authorization", value)]))
    }

    #[test]
    fn an_open_server_closes_as_soon_as_somebody_has_credentials() {
        let (_dir, auth) = auth(&[], true);
        assert_eq!(auth.authenticate(&Method::GET, &HeaderMap::new()), Ok(Principal::Anonymous));
        auth.credentials.add_client("laptop", "laptop", None).unwrap();
        assert_eq!(
            auth.authenticate(&Method::GET, &HeaderMap::new()),
            Err(Refusal::Unauthenticated)
        );
    }

    #[test]
    fn only_known_tokens_are_accepted() {
        let (_dir, auth) = auth(&["alpha"], true);
        assert_eq!(with_token(&auth, "bearer alpha"), Ok(Principal::Token));
        for bad in ["Bearer beta", "Basic alpha", "alpha", "Bearer "] {
            assert_eq!(with_token(&auth, bad), Err(Refusal::Unauthenticated), "{bad}");
        }

        let (_, token) = auth.credentials.add_client("web1", "servers", None).unwrap();
        let client = with_token(&auth, &format!("Bearer {token}")).unwrap();
        assert!(!client.is_admin());
        assert!(client.may_use("servers") && !client.may_use("web1"));
        assert!(auth.clients().unwrap()[0].last_seen.is_some());

        auth.credentials.remove_client("web1").unwrap();
        assert_eq!(with_token(&auth, &format!("Bearer {token}")), Err(Refusal::Unauthenticated));
    }

    #[test]
    fn damaged_credentials_let_nobody_in() {
        let (dir, auth) = auth(&[], true);
        let (_, token) = auth.credentials.add_client("web1", "web1", None).unwrap();
        std::fs::write(dir.path().join("auth/credentials.json"), b"{").unwrap();
        assert!(!auth.is_open());
        assert_eq!(with_token(&auth, &format!("Bearer {token}")), Err(Refusal::Unavailable));
    }

    #[tokio::test]
    async fn sessions_need_the_header_and_end_with_the_password() {
        let (_dir, auth) = auth(&[], false);
        auth.credentials.add_user("yariv", PASSWORD, true).unwrap();
        let home = "127.0.0.1".parse().unwrap();
        let (token, user) = auth.sign_in(home, "Yariv", PASSWORD.into()).await.unwrap();
        assert_eq!(user, Principal::User { name: "yariv".into(), admin: true, repos: Vec::new() });

        let cookie = format!("theme=dark; {SESSION_COOKIE}={token}");
        let bare = headers(&[("cookie", &cookie)]);
        let page = headers(&[("cookie", &cookie), (CSRF_HEADER, "web")]);
        assert_eq!(auth.authenticate(&Method::GET, &bare), Ok(user.clone()));
        assert_eq!(auth.authenticate(&Method::DELETE, &bare), Err(Refusal::Forged));
        assert_eq!(auth.authenticate(&Method::DELETE, &page), Ok(user));
        // A session is not a bearer token.
        assert_eq!(with_token(&auth, &format!("Bearer {token}")), Err(Refusal::Unauthenticated));

        auth.credentials.set_password("yariv", "another long password").unwrap();
        assert_eq!(auth.authenticate(&Method::GET, &bare), Err(Refusal::Unauthenticated));
    }

    #[tokio::test]
    async fn guessing_is_cut_short_per_address() {
        let (_dir, auth) = auth(&[], false);
        auth.credentials.add_user("yariv", PASSWORD, true).unwrap();
        let attacker: IpAddr = "2001:db8::1".parse().unwrap();
        for _ in 0..MAX_ATTEMPTS {
            let result = auth.sign_in(attacker, "yariv", "a wrong guess".into()).await;
            assert_eq!(result.unwrap_err(), SignInError::WrongPassword);
        }
        // Even the right password is refused now, from anywhere in that network...
        let neighbour = "2001:db8::2".parse().unwrap();
        let result = auth.sign_in(neighbour, "yariv", PASSWORD.into()).await;
        assert!(matches!(result, Err(SignInError::TooManyAttempts { .. })));
        // ...but nobody else is locked out, and it does not last forever.
        assert!(auth.sign_in("192.0.2.1".parse().unwrap(), "yariv", PASSWORD.into()).await.is_ok());
        assert!(auth.count_attempt(attacker, Instant::now() + ATTEMPT_WINDOW).is_ok());
    }

    #[test]
    fn sessions_expire() {
        let started = Instant::now();
        let session =
            |used| Session { user: "yariv".into(), password_hash: String::new(), started, used };
        assert!(session(started).is_live(started + SESSION_IDLE / 2));
        assert!(!session(started).is_live(started + SESSION_IDLE));
        // Constant use does not keep a session alive past its limit.
        assert!(!session(started + SESSION_MAX).is_live(started + SESSION_MAX));
    }

    #[test]
    fn generated_tokens_are_long_and_distinct() {
        let first = generate_token().unwrap();
        assert_eq!(first.len(), 64);
        assert_ne!(first, generate_token().unwrap());
    }
}
