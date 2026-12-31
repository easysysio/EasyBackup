//! Working with settings that belong to the whole machine.
//!
//! Only an administrator may read or change those, but a window has no business
//! running as root. So the window starts a second copy of the program through
//! the system's own administrator prompt, and asks it for the few things that
//! need the rights: reading and writing the config file, running its jobs, and
//! installing the agent. The helper lives as long as the window does.
//!
//! They talk over a loopback connection, one JSON document per line. Both ends
//! first prove that they know a secret, which the window leaves in a file only
//! the user and administrators can read.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use easybackup_core::agent::{self, ClientFiles, State};
use easybackup_core::backup::BackupOutcome;
use easybackup_core::chunker::hash_chunk;
use easybackup_core::config::ClientConfig;
use easybackup_core::error::IoContext;
use easybackup_core::service::{Scope, Service};
use easybackup_core::{Error, privacy, util};
use serde::{Deserialize, Serialize};

use crate::worker::backup_progress;

type Result<T> = std::result::Result<T, Error>;

/// How long somebody gets to type the administrator's password.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(180);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// For everything that is not a backup or an installation.
const REPLY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Serialize, Deserialize)]
pub enum Operation {
    /// Asking whether the agent is installed is slow, so it is optional.
    Read {
        service: bool,
    },
    Write(Box<ClientConfig>),
    RunJob(String),
    InstallAgent,
    RestartAgent,
    RemoveAgent,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Settings(Box<Settings>),
    BackedUp(Box<BackupOutcome>),
    /// Carries what to tell the user.
    Done(String),
    Failed(String),
    /// More is to come.
    Progress {
        text: String,
        fraction: Option<f32>,
    },
}

/// Everything the window shows about this machine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    pub config: ClientConfig,
    pub state: State,
    pub agent_running: bool,
    /// Only if it was asked for.
    pub agent_installed: Option<bool>,
    /// Whether macOS keeps protected folders from backups.
    pub blocked: Option<bool>,
}

#[derive(Serialize, Deserialize)]
struct Tagged<T> {
    id: u64,
    body: T,
}

/// Carries out one operation, with whatever rights this process has.
fn perform(
    files: &ClientFiles,
    operation: Operation,
    progress: &dyn Fn(String, Option<f32>),
) -> Result<Reply> {
    let scope = Scope::for_config(&files.config);
    Ok(match operation {
        Operation::Read { service } => {
            let agent_running = agent::is_running(files);
            // Without an agent to ask, what this program may read says most.
            let asked = if agent_running { agent::is_blocked(files) } else { None };
            Reply::Settings(Box::new(Settings {
                config: ClientConfig::stored_at(&files.config)?,
                state: State::load(files),
                agent_running,
                agent_installed: service.then(|| Service::is_installed(scope)),
                blocked: asked.or_else(privacy::is_blocked),
            }))
        }
        Operation::Write(config) => {
            config.save_to(&files.config)?;
            Reply::Done("settings saved".into())
        }
        Operation::RunJob(name) => {
            let outcome = agent::run_job(files, &name, &mut backup_progress(progress))?;
            Reply::BackedUp(Box::new(outcome))
        }
        Operation::InstallAgent => {
            let service = Service::new(&files.config, scope)?;
            service.install()?;
            let mut message = "scheduled backups are on".to_string();
            if service.is_replaceable() {
                message.push_str(&format!(
                    ". It runs as root, so move {} somewhere only an administrator can change it",
                    service.program.display()
                ));
            }
            Reply::Done(message)
        }
        Operation::RestartAgent => {
            Service::restart(scope)?;
            Reply::Done(
                "scheduled backups were restarted. If macOS still blocks them, this shows here \
                 again in a moment"
                    .into(),
            )
        }
        Operation::RemoveAgent => {
            Service::uninstall(scope)?;
            Reply::Done("scheduled backups are off".into())
        }
    })
}

/// A way to reach the settings: directly, or through a helper.
#[derive(Clone)]
pub enum Access {
    Direct(ClientFiles),
    Helper(Arc<Connection>),
}

impl Access {
    /// Direct access, unless only an administrator may change these settings
    /// and this process is not one.
    pub fn direct(files: &ClientFiles) -> Option<Self> {
        let allowed = files.config != ClientConfig::system_path()
            || ClientConfig::check_writable(&files.config).is_ok();
        allowed.then(|| Access::Direct(files.clone()))
    }

    /// Asks for an administrator, and returns access through a helper that has
    /// their rights. Blocks while the system shows its prompt.
    pub fn unlock() -> Result<Self> {
        connect(crate::elevate::start_helper).map(|connection| Access::Helper(Arc::new(connection)))
    }

    pub fn call(
        &self,
        operation: Operation,
        progress: &dyn Fn(String, Option<f32>),
    ) -> Result<Reply> {
        match self {
            Access::Direct(files) => perform(files, operation, progress),
            Access::Helper(connection) => connection.call(operation, progress),
        }
    }

    pub fn read(&self, service: bool) -> Result<Settings> {
        match self.call(Operation::Read { service }, &|_, _| {})? {
            Reply::Settings(settings) => Ok(*settings),
            _ => Err(unexpected()),
        }
    }

    pub fn write(&self, config: ClientConfig) -> Result<()> {
        self.call(Operation::Write(Box::new(config)), &|_, _| {}).map(|_| ())
    }

    /// True once the helper has gone, and with it the rights.
    pub fn is_lost(&self) -> bool {
        match self {
            Access::Direct(_) => false,
            Access::Helper(connection) => lock(&connection.waiting).is_none(),
        }
    }
}

fn unexpected() -> Error {
    Error::other("the administrator helper gave an unexpected answer")
}

fn lost() -> Error {
    Error::other("the administrator helper has stopped; unlock the settings again")
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Callers waiting for an answer, or `None` once there will be no more.
type Waiting = Arc<Mutex<Option<HashMap<u64, Sender<Reply>>>>>;

/// The window's end of the connection to a helper.
pub struct Connection {
    stream: Mutex<TcpStream>,
    waiting: Waiting,
    next: AtomicU64,
}

impl Connection {
    fn new(stream: TcpStream, reader: BufReader<TcpStream>) -> Self {
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let answers = waiting.clone();
        std::thread::spawn(move || {
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let Ok(reply) = serde_json::from_str::<Tagged<Reply>>(&line) else { break };
                let caller =
                    lock(&answers).as_ref().and_then(|callers| callers.get(&reply.id).cloned());
                if let Some(caller) = caller {
                    let _ = caller.send(reply.body);
                }
            }
            // Dropping the senders tells everybody who is still waiting.
            *lock(&answers) = None;
        });
        Self { stream: Mutex::new(stream), waiting, next: AtomicU64::new(0) }
    }

    fn call(&self, operation: Operation, progress: &dyn Fn(String, Option<f32>)) -> Result<Reply> {
        let patient = !matches!(operation, Operation::Read { .. } | Operation::Write(_));
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = channel();
        lock(&self.waiting).as_mut().ok_or_else(lost)?.insert(id, sender);

        let answer = send(&self.stream, id, operation)
            .map_err(|_| lost())
            .and_then(|()| await_reply(&receiver, patient, progress));
        if let Some(callers) = lock(&self.waiting).as_mut() {
            callers.remove(&id);
        }
        answer
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = lock(&self.stream).shutdown(Shutdown::Both);
    }
}

fn await_reply(
    receiver: &Receiver<Reply>,
    patient: bool,
    progress: &dyn Fn(String, Option<f32>),
) -> Result<Reply> {
    loop {
        let reply = if patient {
            receiver.recv().map_err(|_| lost())?
        } else {
            receiver.recv_timeout(REPLY_TIMEOUT).map_err(|_| lost())?
        };
        match reply {
            Reply::Progress { text, fraction } => progress(text, fraction),
            Reply::Failed(message) => return Err(Error::other(message)),
            reply => return Ok(reply),
        }
    }
}

fn send<T: Serialize>(stream: &Mutex<TcpStream>, id: u64, body: T) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(&Tagged { id, body })?;
    line.push(b'\n');
    lock(stream).write_all(&line)
}

/// Shows that `who` knows the secret, without giving it away.
fn proof(who: &str, secret: &str) -> String {
    hash_chunk(format!("easybackup helper, {who}: {secret}").as_bytes())
}

fn say(stream: &mut TcpStream, line: &str) -> std::io::Result<()> {
    stream.write_all(format!("{line}\n").as_bytes())
}

fn hear(reader: &mut BufReader<TcpStream>, expected: &str) -> std::io::Result<bool> {
    let mut line = String::new();
    // Whoever is there is not trusted yet, so read no more than a proof.
    reader.by_ref().take(expected.len() as u64 + 1).read_line(&mut line)?;
    Ok(line.trim_end() == expected)
}

/// Removes the directory with the secret in it, however things turn out.
struct SecretDir(std::path::PathBuf);

impl Drop for SecretDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| Error::other(format!("no source of randomness: {e}")))?;
    Ok(hash_chunk(&bytes))
}

/// Starts a helper with `start`, which gets the port to connect to and the file
/// with the secret, and waits for it to come forward.
fn connect(start: impl FnOnce(u16, &Path) -> Result<Child>) -> Result<Connection> {
    let network = |e| Error::io("could not talk to the administrator helper", e);
    let secret_text = secret()?;
    let dir = SecretDir(std::env::temp_dir().join(format!("easybackup-{}", &secret()?[..16])));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir.0).path_context("create", &dir.0)?;
    let file = dir.0.join("secret");
    util::write_private(&file, secret_text.as_bytes()).path_context("write", &file)?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(network)?;
    listener.set_nonblocking(true).map_err(network)?;
    let mut child = start(listener.local_addr().map_err(network)?.port(), &file)?;

    let deadline = Instant::now() + PROMPT_TIMEOUT;
    loop {
        // Anybody on this machine can connect; only the helper can go on.
        if let Ok((stream, _)) = listener.accept()
            && let Ok(connection) = welcome(stream, &secret_text)
        {
            // Collects the exit status whenever the helper ends.
            std::thread::spawn(move || child.wait());
            return Ok(connection);
        }
        if let Ok(Some(status)) = child.try_wait()
            && !status.success()
        {
            return Err(Error::other("no administrator gave permission, so nothing was changed"));
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::other("nobody answered the administrator prompt"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn welcome(mut stream: TcpStream, secret: &str) -> std::io::Result<Connection> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    if !hear(&mut reader, &proof("helper", secret))? {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    say(&mut stream, &proof("window", secret))?;
    stream.set_read_timeout(None)?;
    Ok(Connection::new(stream, reader))
}

/// The helper itself: serves the window that listens on `port` until it closes.
pub fn serve(files: &ClientFiles, port: u16, secret_file: &Path) -> Result<()> {
    let network = |e| Error::io("could not talk to the EasyBackup window", e);
    let secret = std::fs::read_to_string(secret_file).path_context("read", secret_file)?;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(network)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).map_err(network)?;
    let mut reader = BufReader::new(stream.try_clone().map_err(network)?);
    say(&mut stream, &proof("helper", &secret)).map_err(network)?;
    if !hear(&mut reader, &proof("window", &secret)).map_err(network)? {
        return Err(Error::other("that is not the EasyBackup window; refusing to serve it"));
    }
    stream.set_read_timeout(None).map_err(network)?;

    let stream = Arc::new(Mutex::new(stream));
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let request: Tagged<Operation> = serde_json::from_str(&line)?;
        let (files, stream) = (files.clone(), stream.clone());
        // A backup takes a while, and the window keeps asking how things are.
        std::thread::spawn(move || {
            let progress = |text: String, fraction: Option<f32>| {
                let _ = send(&stream, request.id, Reply::Progress { text, fraction });
            };
            let reply = perform(&files, request.body, &progress)
                .unwrap_or_else(|error| Reply::Failed(error.to_string()));
            let _ = send(&stream, request.id, reply);
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that ends well, standing in for the administrator prompt.
    fn prompt() -> Child {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.arg("--list").stdout(std::process::Stdio::null()).spawn().unwrap()
    }

    fn connected(files: &ClientFiles) -> Access {
        let files = files.clone();
        let connection = connect(|port, secret| {
            let secret = secret.to_path_buf();
            std::thread::spawn(move || serve(&files, port, &secret));
            Ok(prompt())
        });
        Access::Helper(Arc::new(connection.unwrap()))
    }

    #[test]
    fn settings_are_read_and_written_through_the_helper() {
        let home = tempfile::tempdir().unwrap();
        let files = ClientFiles::new(home.path().join("config.json"));
        let access = connected(&files);

        let mut settings = access.read(false).unwrap();
        assert_eq!(settings.config, ClientConfig::default());
        settings.config.repo = Some("laptop".into());
        access.write(settings.config.clone()).unwrap();
        assert_eq!(ClientConfig::stored_at(&files.config).unwrap(), settings.config);

        let error = access.call(Operation::RunJob("none".into()), &|_, _| {}).unwrap_err();
        assert!(error.to_string().contains("none"), "{error}");
        assert!(!access.is_lost());
        assert!(access.read(false).is_ok(), "a failure does not end the connection");
    }

    #[test]
    fn strangers_are_not_served_by_either_side() {
        // Somebody else gets to the window's port first.
        let home = tempfile::tempdir().unwrap();
        let files = ClientFiles::new(home.path().join("config.json"));
        let served = files.clone();
        let connection = connect(|port, secret| {
            let mut stranger = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            say(&mut stranger, &proof("helper", "a guess")).unwrap();
            let secret = secret.to_path_buf();
            std::thread::spawn(move || serve(&served, port, &secret));
            Ok(prompt())
        })
        .unwrap();
        assert!(Access::Helper(Arc::new(connection)).read(false).is_ok());

        // Somebody else listens where the window should be.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let secret = home.path().join("secret");
        std::fs::write(&secret, "the secret").unwrap();
        let helper = std::thread::spawn(move || serve(&files, port, &secret));
        let (mut stream, _) = listener.accept().unwrap();
        say(&mut stream, &proof("window", "a guess")).unwrap();
        assert!(helper.join().unwrap().unwrap_err().to_string().contains("refusing"));
    }

    #[test]
    fn a_refused_prompt_is_reported() {
        let refused = connect(|_, _| {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.arg("--no-such-flag").stderr(std::process::Stdio::null());
            Ok(command.stdout(std::process::Stdio::null()).spawn().unwrap())
        });
        assert!(refused.err().unwrap().to_string().contains("permission"));
    }

    #[test]
    fn losing_the_helper_is_noticed() {
        let home = tempfile::tempdir().unwrap();
        let access = connected(&ClientFiles::new(home.path().join("config.json")));
        let Access::Helper(connection) = &access else { unreachable!() };
        lock(&connection.stream).shutdown(Shutdown::Both).unwrap();
        assert!(access.read(false).is_err());
        for _ in 0..100 {
            if access.is_lost() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the connection should count as lost");
    }
}
