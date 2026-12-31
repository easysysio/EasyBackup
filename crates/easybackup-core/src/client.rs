//! Blocking HTTP client for the EasyBackup server.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use ureq::Body;
use ureq::http::{Response, Uri};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{ConnectProxyConnector, Connector, TcpConnector};

use crate::chunker::hash_chunk;
use crate::error::{Error, Result};
use crate::manifest::{
    PROTOCOL_VERSION, Snapshot, SnapshotSummary, validate_hash, validate_repo_name,
};
use crate::protocol::{
    ErrorBody, FailureReport, GcReport, Identity, MAX_ASKED_CHUNKS, MAX_CHECKED_CHUNKS,
    MAX_MANIFEST_BYTES, MissingChunksRequest, MissingChunksResponse, NewClientResponse,
    RegisterRequest, RepoInfo, ServerInfo, ServerStats,
};
use crate::tls::{Fingerprint, Observed, TlsConnector};

/// Chunks are at most a few MiB, but manifests of large trees can be big.
const MAX_RESPONSE_BYTES: u64 = 2 * MAX_MANIFEST_BYTES as u64;
const RETRIES: u32 = 3;

/// For a request and its answer, unless a manifest is among them.
const PATIENCE: Duration = Duration::from_secs(5 * 60);
/// For the server to act on a manifest: it checks that every chunk is there,
/// and may have to finish a cleanup first.
const LONG_PATIENCE: Duration = Duration::from_secs(60 * 60);
/// For telling the server that a job failed.
const REPORT_PATIENCE: Duration = Duration::from_secs(20);
/// The slowest link worth waiting for, in bytes per second.
const SLOWEST_LINK: u64 = 4 * 1024;

/// How long a backup or restore that has begun waits for a server that went
/// away: enough for it to restart, or for an update of its machine.
const OUTAGE: Duration = Duration::from_secs(5 * 60);
const LONGEST_PAUSE: Duration = Duration::from_secs(10);

/// Which servers a [`Client`] is willing to talk to.
#[derive(Debug, Clone, Default)]
pub struct Trust {
    /// Accept exactly this certificate, instead of ones from public authorities.
    pub fingerprint: Option<Fingerprint>,
    /// Allow `http://` to other machines, sending the token and the files in
    /// the clear. Only sensible inside a VPN or another encrypted tunnel.
    pub allow_http: bool,
}

#[derive(Debug, Clone)]
pub struct Client {
    agent: ureq::Agent,
    base_url: String,
    token: Option<String>,
    trust: Trust,
    observed: Arc<Mutex<Observed>>,
    /// How long to wait for the server to come back, once it has answered.
    outage: Duration,
    answered: Arc<AtomicBool>,
}

impl Client {
    /// A client that trusts servers with a publicly signed certificate.
    pub fn new(base_url: &str, token: Option<String>) -> Result<Self> {
        Self::with_trust(base_url, token, Trust::default())
    }

    pub fn with_trust(base_url: &str, token: Option<String>, trust: Trust) -> Result<Self> {
        let base_url = normalize_base_url(base_url)?;
        if !trust.allow_http && base_url.starts_with("http://") && !is_loopback(&base_url) {
            return Err(Error::Config(format!(
                "refusing to use {base_url}: over http:// the access token and every file would \
                 cross the network unencrypted. Use https://, or allow it explicitly with \
                 `easybackup config set --allow-http true` if a VPN already protects this link"
            )));
        }

        let config = ureq::Agent::config_builder()
            .timeout_global(Some(PATIENCE))
            .timeout_connect(Some(Duration::from_secs(15)))
            // We want the response body of a failure, not just its status code.
            .http_status_as_error(false)
            // The server never redirects, and following one could leave TLS behind.
            .max_redirects(0)
            .user_agent(concat!("easybackup/", env!("CARGO_PKG_VERSION")))
            .build();
        let observed = Arc::new(Mutex::new(Observed::default()));
        let connector =
            ().chain(ConnectProxyConnector::default())
                .chain(TcpConnector::default())
                .chain(TlsConnector::new(trust.fingerprint, observed.clone())?);
        let agent = ureq::Agent::with_parts(config, connector, DefaultResolver::default());
        Ok(Self {
            agent,
            base_url,
            token,
            trust,
            observed,
            outage: Duration::ZERO,
            answered: Arc::default(),
        })
    }

    /// For long work, which should survive a restart of the server. A server
    /// that never answered is still given up on soon.
    pub(crate) fn patient(&self) -> Self {
        Self { outage: OUTAGE, answered: Arc::default(), ..self.clone() }
    }

    /// Fingerprint of the certificate the server last presented, trusted or not.
    pub fn server_fingerprint(&self) -> Option<Fingerprint> {
        self.observed.lock().unwrap_or_else(|e| e.into_inner()).fingerprint
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn info(&self) -> Result<ServerInfo> {
        let info: ServerInfo = self.get_json("/v1/info")?;
        if info.protocol != PROTOCOL_VERSION {
            return Err(Error::Protocol(format!(
                "server speaks protocol {} but this build speaks {PROTOCOL_VERSION}",
                info.protocol
            )));
        }
        Ok(info)
    }

    /// Who the server takes this client to be.
    pub fn whoami(&self) -> Result<Identity> {
        self.get_json("/v1/whoami")
    }

    /// Adds this machine to the server, for somebody with an account there, and
    /// returns the token it gets.
    pub fn register(&self, request: &RegisterRequest) -> Result<NewClientResponse> {
        // Also makes sure that this is an EasyBackup server at all before a
        // password is sent to it.
        let anonymous = Self { token: None, ..self.clone() };
        if !anonymous.info()?.has_users {
            return Err(Error::Config(format!(
                "this server has no accounts yet. Open {} in a browser to create the \
                 administrator account, then register this machine",
                self.base_url
            )));
        }
        // Not retried: each attempt counts towards the limit on wrong passwords,
        // and a lost answer may still have added the client.
        let res = self
            .agent
            .post(self.url("/v1/register"))
            .send_json(request)
            .map_err(|e| self.transport_error(e))?;
        read_json(res).map_err(|error| match error {
            Error::Server { status: 409, message } => Error::Server {
                status: 409,
                message: format!(
                    "{message}. Choose another name or, if this is the same machine, first \
                     revoke the old one under Clients on the server's web page; its backups \
                     are kept. If you do not see it there, ask an administrator"
                ),
            },
            other => other,
        })
    }

    /// Checks that the server accepts this client's token for `repo`.
    pub fn check_access(&self, repo: &str) -> Result<()> {
        validate_repo_name(repo)?;
        match self.whoami()?.repo {
            Some(own) if own != repo => Err(Error::Config(format!(
                "this machine's token is for repository `{own}`, not `{repo}`"
            ))),
            _ => Ok(()),
        }
    }

    pub fn repos(&self) -> Result<Vec<RepoInfo>> {
        self.get_json("/v1/repos")
    }

    pub fn stats(&self) -> Result<ServerStats> {
        self.get_json("/v1/stats")
    }

    /// Asks which of `hashes` the server does not already hold.
    pub fn missing_chunks(&self, repo: &str, hashes: &[String]) -> Result<Vec<String>> {
        validate_repo_name(repo)?;
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let url = self.url(&format!("/v1/repos/{repo}/chunks/missing"));
        debug_assert!(hashes.len() <= MAX_ASKED_CHUNKS);
        let body = MissingChunksRequest { hashes: hashes.to_vec() };
        let response: MissingChunksResponse = self.retry(|| {
            let res = self
                .authorize(self.agent.post(&url))
                .send_json(&body)
                .map_err(|e| self.transport_error(e))?;
            read_json(res)
        })?;
        Ok(response.missing)
    }

    /// Has the server read each of `hashes`, and returns those that are missing
    /// or damaged. At most [`MAX_CHECKED_CHUNKS`] at a time.
    pub fn check_chunks(&self, repo: &str, hashes: &[String]) -> Result<Vec<String>> {
        validate_repo_name(repo)?;
        let url = self.url(&format!("/v1/repos/{repo}/chunks/check"));
        debug_assert!(hashes.len() <= MAX_CHECKED_CHUNKS);
        let body = MissingChunksRequest { hashes: hashes.to_vec() };
        let response: MissingChunksResponse = self
            .retry(|| {
                let res = self
                    .authorize(self.agent.post(&url))
                    .send_json(&body)
                    .map_err(|e| self.transport_error(e))?;
                read_json(res)
            })
            .map_err(|error| match error {
                Error::Server { status: 404 | 405, .. } => Error::Protocol(
                    "this server is too old to check what it stored; update it to 0.1.2 or later"
                        .into(),
                ),
                error => error,
            })?;
        Ok(response.missing)
    }

    pub fn put_chunk(&self, hash: &str, data: &[u8]) -> Result<()> {
        validate_hash(hash)?;
        let url = self.url(&format!("/v1/chunks/{hash}"));
        self.retry(|| {
            let res = self
                .authorize(self.agent.put(&url))
                .content_type("application/octet-stream")
                .send(data)
                .map_err(|e| self.transport_error(e))?;
            check_status(res).map(|_| ())
        })
    }

    /// Downloads a chunk and verifies that it hashes to the address we asked for.
    pub fn get_chunk(&self, hash: &str) -> Result<Vec<u8>> {
        validate_hash(hash)?;
        let url = self.url(&format!("/v1/chunks/{hash}"));
        let data = self.retry(|| {
            let res =
                self.authorize(self.agent.get(&url)).call().map_err(|e| self.transport_error(e))?;
            let mut res = check_status(res)?;
            res.body_mut()
                .with_config()
                .limit(MAX_RESPONSE_BYTES)
                .read_to_vec()
                .map_err(|e| Error::Transport(format!("could not read chunk {hash}: {e}")))
        })?;

        let actual = hash_chunk(&data);
        if actual != hash {
            return Err(Error::Integrity { hash: hash.to_string(), actual });
        }
        Ok(data)
    }

    /// Downloads one file from a snapshot, reassembled by the server.
    ///
    /// The server streams the file's chunks, so this is a single request rather
    /// than one per chunk. Whole-tree work should still go through
    /// [`crate::restore`], which writes to disk instead of to memory.
    pub fn download_file(&self, repo: &str, id: &str, path: &str) -> Result<Vec<u8>> {
        validate_repo_name(repo)?;
        validate_snapshot_id(id)?;
        let url = self
            .url(&format!("/v1/repos/{repo}/snapshots/{id}/file?path={}", percent_encode(path)));
        self.retry(|| {
            let res =
                self.authorize(self.agent.get(&url)).call().map_err(|e| self.transport_error(e))?;
            let mut res = check_status(res)?;
            res.body_mut()
                .with_config()
                .limit(MAX_RESPONSE_BYTES)
                .read_to_vec()
                .map_err(|e| Error::Transport(format!("could not read `{path}`: {e}")))
        })
    }

    /// Tells the server that a job failed. Tried once and not for long: whoever
    /// waits for the job already knows.
    pub fn report_failure(&self, repo: &str, report: &FailureReport) -> Result<()> {
        validate_repo_name(repo)?;
        let url = self.url(&format!("/v1/repos/{repo}/failures"));
        let res = self
            .authorize(self.agent.post(&url))
            .content_type("application/json")
            .config()
            .timeout_global(Some(REPORT_PATIENCE))
            .build()
            .send(&serde_json::to_vec(report)?[..])
            .map_err(|e| self.transport_error(e))?;
        check_status(res).map(|_| ())
    }

    pub fn create_snapshot(&self, snapshot: &Snapshot) -> Result<SnapshotSummary> {
        validate_repo_name(&snapshot.repo)?;
        let url = self.url(&format!("/v1/repos/{}/snapshots", snapshot.repo));
        let manifest = serde_json::to_vec(snapshot)?;
        let sending = PATIENCE + Duration::from_secs(manifest.len() as u64 / SLOWEST_LINK);
        // Safe to repeat: the server recognises a snapshot it already has.
        self.retry(|| {
            let res = self
                .authorize(self.agent.post(&url))
                .content_type("application/json")
                .config()
                .timeout_global(None)
                .timeout_send_body(Some(sending))
                .timeout_recv_response(Some(LONG_PATIENCE))
                .timeout_recv_body(Some(PATIENCE))
                .build()
                .send(&manifest[..])
                .map_err(|e| self.transport_error(e))?;
            read_json(res)
        })
    }

    /// Lists snapshots, newest first. `repo` of `None` spans every repository.
    pub fn snapshots(&self, repo: Option<&str>) -> Result<Vec<SnapshotSummary>> {
        match repo {
            Some(repo) => {
                validate_repo_name(repo)?;
                match self.get_json(&format!("/v1/repos/{repo}/snapshots")) {
                    // The first backup creates the repository.
                    Err(Error::Server { status: 404, .. }) => Ok(Vec::new()),
                    result => result,
                }
            }
            None => self.get_json("/v1/snapshots"),
        }
    }

    pub fn snapshot(&self, repo: &str, id: &str) -> Result<Snapshot> {
        validate_repo_name(repo)?;
        validate_snapshot_id(id)?;
        let url = self.url(&format!("/v1/repos/{repo}/snapshots/{id}"));
        self.retry(|| {
            let res = self
                .authorize(self.agent.get(&url))
                .config()
                .timeout_global(None)
                .timeout_recv_response(Some(PATIENCE))
                .timeout_recv_body(Some(LONG_PATIENCE))
                .build()
                .call()
                .map_err(|e| self.transport_error(e))?;
            read_json(res)
        })
    }

    pub fn delete_snapshot(&self, repo: &str, id: &str) -> Result<()> {
        validate_repo_name(repo)?;
        validate_snapshot_id(id)?;
        let url = self.url(&format!("/v1/repos/{repo}/snapshots/{id}"));
        let mut attempts = 0;
        self.retry(|| {
            attempts += 1;
            let res = self
                .authorize(self.agent.delete(&url))
                .call()
                .map_err(|e| self.transport_error(e))?;
            match check_status(res) {
                // The first attempt worked, and only its answer got lost.
                Err(Error::Server { status: 404, .. }) if attempts > 1 => Ok(()),
                result => result.map(|_| ()),
            }
        })
    }

    /// Deletes chunks that no snapshot references any more. Administrators only.
    pub fn collect_garbage(&self) -> Result<GcReport> {
        let url = self.url("/v1/maintenance/gc");
        let res = self
            .authorize(self.agent.post(&url))
            .config()
            .timeout_global(None)
            .timeout_recv_response(Some(6 * LONG_PATIENCE))
            .timeout_recv_body(Some(PATIENCE))
            .build()
            .send_empty()
            .map_err(|e| self.transport_error(e))?;
        read_json(res)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = self.url(path);
        self.retry(|| {
            let res =
                self.authorize(self.agent.get(&url)).call().map_err(|e| self.transport_error(e))?;
            read_json(res)
        })
    }

    fn authorize<T>(&self, request: ureq::RequestBuilder<T>) -> ureq::RequestBuilder<T> {
        match &self.token {
            Some(token) => request.header("Authorization", &format!("Bearer {token}")),
            None => request,
        }
    }

    /// Explains a request that got no response at all.
    fn transport_error(&self, error: ureq::Error) -> Error {
        let refused = self.observed.lock().unwrap_or_else(|e| e.into_inner()).refused.take();
        if let (Some(reason), Some(fingerprint)) = (refused, self.server_fingerprint()) {
            return Error::UntrustedServer {
                url: self.base_url.clone(),
                fingerprint,
                pinned: self.trust.fingerprint,
                reason,
            };
        }

        let text = error.to_string();
        let hint = if text.contains("InvalidContentType") {
            " (the server answered without TLS; if it was started with --no-tls, use http://)"
        } else if self.base_url.starts_with("http://")
            && !matches!(&error, ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::ConnectionRefused)
        {
            " (EasyBackup servers use https:// unless started with --no-tls)"
        } else {
            ""
        };
        Error::Transport(format!("{text}{hint}"))
    }

    /// Backups run for a long time over links that hiccup; retry the transient
    /// failures rather than losing an hour of uploaded chunks.
    fn retry<T>(&self, mut operation: impl FnMut() -> Result<T>) -> Result<T> {
        let mut attempt = 0;
        let mut failing_since = None;
        loop {
            let result = operation();
            // Of a server that restarts, a proxy in front of it says 502 to 504.
            let away = matches!(
                &result,
                Err(Error::Transport(_) | Error::Server { status: 502..=504, .. })
            );
            if !away {
                self.answered.store(true, Ordering::Relaxed);
            }
            let since = *failing_since.get_or_insert_with(Instant::now);
            let wait =
                away && self.answered.load(Ordering::Relaxed) && since.elapsed() < self.outage;
            match result {
                Err(error) if error.is_transient() && (wait || attempt + 1 < RETRIES) => {
                    let backoff = Duration::from_millis(250 << attempt.min(6)).min(LONGEST_PAUSE);
                    tracing::warn!(%error, ?backoff, "request failed, retrying");
                    std::thread::sleep(backoff);
                    attempt += 1;
                }
                result => {
                    if away {
                        // A restore goes on to the next file: do not wait again.
                        self.answered.store(false, Ordering::Relaxed);
                    }
                    return result;
                }
            }
        }
    }
}

fn read_json<T: DeserializeOwned>(response: Response<Body>) -> Result<T> {
    let mut response = check_status(response)?;
    response.body_mut().with_config().limit(MAX_RESPONSE_BYTES).read_json().map_err(|error| {
        match error {
            ureq::Error::Json(error) if !error.is_io() && !error.is_eof() => {
                Error::Protocol(format!("could not decode the server's response: {error}"))
            }
            // Cut off in the middle, so asking again may well help.
            error => Error::Transport(format!("could not read the server's response: {error}")),
        }
    })
}

fn check_status(mut response: Response<Body>) -> Result<Response<Body>> {
    let status = response.status().as_u16();
    if status < 300 {
        return Ok(response);
    }
    if status < 400 {
        // An EasyBackup server never does this, so nothing has reached one.
        let to = response.headers().get("location").and_then(|to| to.to_str().ok());
        let to = to.unwrap_or("another address");
        let message = format!("it sends us on to {to}; use that server's own address instead");
        return Err(Error::Server { status, message });
    }
    let body = response.body_mut().read_to_string().unwrap_or_default();
    let message = serde_json::from_str::<ErrorBody>(&body).map(|e| e.error).unwrap_or_else(|_| {
        let trimmed = body.trim();
        if trimmed.is_empty() { "no details".to_string() } else { trimmed.to_string() }
    });
    Err(Error::Server { status, message })
}

fn normalize_base_url(input: &str) -> Result<String> {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(Error::Config("server address is empty".into()));
    }
    let url =
        if trimmed.contains("://") { trimmed.to_string() } else { format!("https://{trimmed}") };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(Error::Config(format!("server address must be http or https, got `{input}`")));
    }
    Ok(url)
}

/// True when the address cannot leave this machine.
fn is_loopback(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else { return false };
    let host = uri.host().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|address| address.is_loopback())
}

/// Percent-encodes a value for use in a query string.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn validate_snapshot_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if ok { Ok(()) } else { Err(Error::other(format!("`{id}` is not a valid snapshot id"))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls_get_a_scheme_and_lose_trailing_slashes() {
        assert_eq!(normalize_base_url("example.com:8787/").unwrap(), "https://example.com:8787");
        assert_eq!(normalize_base_url(" https://backup.lan/ ").unwrap(), "https://backup.lan");
        assert!(normalize_base_url("").is_err());
        assert!(normalize_base_url("ftp://backup.lan").is_err());
    }

    #[test]
    fn plain_http_is_refused_beyond_this_machine() {
        for local in ["http://localhost:8787", "http://127.0.0.1:1", "http://[::1]:8787"] {
            assert!(Client::new(local, None).is_ok(), "{local} should be allowed");
        }
        for remote in [
            "http://backup.lan:8787",
            "http://192.168.1.5",
            "http://127.0.0.1.example.com",
            "http://localhost@example.com",
        ] {
            assert!(Client::new(remote, None).is_err(), "{remote} should be refused");
        }
        let trust = Trust { allow_http: true, ..Trust::default() };
        assert!(Client::with_trust("http://backup.lan:8787", None, trust).is_ok());
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(percent_encode("notes/a b.txt"), "notes%2Fa%20b.txt");
        assert_eq!(percent_encode("plain-name_1.txt"), "plain-name_1.txt");
        // Nothing that could end the query string or start a new parameter survives.
        assert_eq!(percent_encode("a&b=c#d"), "a%26b%3Dc%23d");
    }

    #[test]
    fn snapshot_ids_are_restricted() {
        assert!(validate_snapshot_id("20260826-abc123").is_ok());
        for bad in ["", "../etc", "has space", "a/b"] {
            assert!(validate_snapshot_id(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn a_backup_waits_for_a_server_that_restarts_but_not_for_one_that_never_was() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        fn answer_once(listener: &TcpListener) {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n";
            stream.write_all(format!("{head}[]").as_bytes()).unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = Client::new(&format!("http://{address}"), None).unwrap().patient();
        let server = std::thread::spawn(move || {
            answer_once(&listener);
            drop(listener);
            // Longer than the usual three attempts take.
            std::thread::sleep(Duration::from_secs(2));
            answer_once(&TcpListener::bind(address).unwrap());
        });
        client.repos().unwrap();
        client.repos().expect("it came back");
        server.join().unwrap();

        let started = Instant::now();
        let nobody = Client::new(&format!("http://{address}"), None).unwrap().patient();
        assert!(matches!(nobody.repos(), Err(Error::Transport(_))));
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
