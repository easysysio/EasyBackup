//! Sends email, through a mail server that an administrator chose.
//!
//! Its settings are in `<data>/auth/mail.json`. The password in there has to be
//! readable, as the mail server wants to have it, so the file is private to the
//! server's account, and the password never leaves for the web page again.

use std::error::Error as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use easybackup_core::protocol::{MailInfo, MailSecurity, MailSettings};
use easybackup_core::util;
use lettre::message::Mailbox;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, CertificateStore, Tls, TlsParameters};
use lettre::{Address, Message, SmtpTransport, Transport};

use crate::credentials::own_like;

/// For each step of talking to the mail server.
const PATIENCE: Duration = Duration::from_secs(30);
const MAX_RECIPIENTS: usize = 20;

#[derive(Debug, thiserror::Error)]
pub enum MailError {
    #[error("{0}")]
    Invalid(String),
    #[error("no mail server is set")]
    NotSet,
    #[error("the email could not be sent: {0}")]
    NotSent(String),
    #[error("could not use {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

type Result<T> = std::result::Result<T, MailError>;

/// How sending went since the server started.
#[derive(Debug, Default)]
struct Status {
    last_sent_at: Option<String>,
    last_error: Option<String>,
}

#[derive(Debug)]
pub struct Mailer {
    data: PathBuf,
    status: Mutex<Status>,
}

impl Mailer {
    /// For the server whose data directory is `data`.
    pub fn new(data: &Path) -> Self {
        Self { data: data.to_path_buf(), status: Mutex::default() }
    }

    fn path(&self) -> PathBuf {
        self.data.join("auth").join("mail.json")
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn failed(&self) -> impl Fn(std::io::Error) -> MailError {
        let path = self.path().display().to_string();
        move |source| MailError::Io { path: path.clone(), source }
    }

    fn settings(&self) -> Result<Option<MailSettings>> {
        match std::fs::read(self.path()) {
            Ok(json) => {
                serde_json::from_slice(&json).map(Some).map_err(|e| self.failed()(e.into()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(self.failed()(error)),
        }
    }

    pub fn is_set(&self) -> bool {
        !matches!(self.settings(), Ok(None))
    }

    /// `None` if there is no mail server.
    pub fn info(&self) -> Result<Option<MailInfo>> {
        let status = self.status();
        Ok(self.settings()?.map(|settings| MailInfo {
            host: settings.host,
            port: settings.port,
            security: settings.security,
            username: settings.username,
            from: settings.from,
            to: settings.to,
            last_sent_at: status.last_sent_at.clone(),
            last_error: status.last_error.clone(),
        }))
    }

    pub fn set(&self, mut new: MailSettings) -> Result<()> {
        if new.username.is_some() && new.password.is_none() {
            // Never to another server: whoever may choose that one must not get
            // to see the password this way.
            let same = |old: &MailSettings| {
                (&old.host, old.port, old.security, &old.username)
                    == (&new.host, new.port, new.security, &new.username)
            };
            // Settings that cannot be read are to be replaced.
            new.password = self.settings().ok().flatten().filter(same).and_then(|old| old.password);
        }
        check(&new)?;
        let auth = self.data.join("auth");
        let staged = auth.join("mail.new");
        let json = serde_json::to_vec_pretty(&new).map_err(|e| self.failed()(e.into()))?;
        std::fs::create_dir_all(&auth)
            .and_then(|()| own_like(&auth, &self.data))
            .and_then(|()| util::write_private(&staged, &json))
            .and_then(|()| own_like(&staged, &self.data))
            .and_then(|()| std::fs::rename(&staged, self.path()))
            .map_err(self.failed())?;
        *self.status() = Status::default();
        Ok(())
    }

    /// Forgets the settings, and with them the password.
    pub fn remove(&self) -> Result<()> {
        match std::fs::remove_file(self.path()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(self.failed()(error)),
            _ => Ok(()),
        }
    }

    /// Sends a text to everybody who is to get alerts. Takes as long as the mail
    /// server does.
    pub fn send(&self, subject: &str, text: String) -> Result<()> {
        let settings = self.settings()?.ok_or(MailError::NotSet)?;
        let result = deliver(&settings, subject, text);
        let mut status = self.status();
        match &result {
            Ok(()) => {
                *status = Status { last_sent_at: Some(util::now_rfc3339()), last_error: None };
            }
            Err(error) => status.last_error = Some(error.to_string()),
        }
        result
    }
}

fn check(settings: &MailSettings) -> Result<()> {
    let invalid = |message: &str| Err(MailError::Invalid(message.into()));
    let host = &settings.host;
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':');
    if host.is_empty() || host.len() > 253 || !host.chars().all(allowed) {
        return invalid("enter the mail server's name, such as smtp.example.com");
    }
    if settings.port == 0 {
        return invalid("enter the mail server's port, such as 587");
    }
    if settings.to.is_empty() || settings.to.len() > MAX_RECIPIENTS {
        return invalid("enter at least one address to send to, and at most 20");
    }
    for address in settings.to.iter().chain([&settings.from]) {
        mailbox(address)?;
    }
    match (&settings.username, &settings.password) {
        (None, None) => {}
        (Some(name), Some(password)) if !name.is_empty() && !password.is_empty() => {
            if settings.security == MailSecurity::None && !is_local(host) {
                return invalid("a password needs an encrypted connection");
            }
        }
        _ => return invalid("enter both a user name and its password, or neither"),
    }
    Ok(())
}

fn is_local(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback())
}

fn mailbox(address: &str) -> Result<Mailbox> {
    let address = address
        .parse::<Address>()
        .map_err(|_| MailError::Invalid(format!("`{address}` is not an email address")))?;
    Ok(Mailbox::new(None, address))
}

fn deliver(settings: &MailSettings, subject: &str, text: String) -> Result<()> {
    let mut from = mailbox(&settings.from)?;
    from.name = Some("EasyBackup".into());
    let mut message = Message::builder()
        .from(from)
        .subject(subject)
        .message_id(None)
        .header(ContentType::TEXT_PLAIN);
    for address in &settings.to {
        message = message.to(mailbox(address)?);
    }
    let message = message.body(text).map_err(|error| MailError::NotSent(error.to_string()))?;

    let tls = match settings.security {
        MailSecurity::None => Tls::None,
        // Never without TLS, whatever the server says or somebody makes it say.
        MailSecurity::Starttls => Tls::Required(tls_parameters(&settings.host)?),
        MailSecurity::Tls => Tls::Wrapper(tls_parameters(&settings.host)?),
    };
    // Only "dangerous" for leaving the TLS to us.
    let mut transport = SmtpTransport::builder_dangerous(&settings.host)
        .port(settings.port)
        .tls(tls)
        .timeout(Some(PATIENCE));
    if let (Some(name), Some(password)) = (&settings.username, &settings.password) {
        transport = transport.credentials(Credentials::new(name.clone(), password.clone()));
    }
    transport.build().send(&message).map_err(|error| MailError::NotSent(explain(&error)))?;
    Ok(())
}

/// Trusts the usual authorities, which not every small system comes with, and
/// those that this one was told to trust, such as a company's own.
fn tls_parameters(host: &str) -> Result<TlsParameters> {
    let failed = |error: lettre::transport::smtp::Error| MailError::NotSent(explain(&error));
    let mut parameters =
        TlsParameters::builder(host.to_string()).certificate_store(CertificateStore::WebpkiRoots);
    for certificate in rustls_native_certs::load_native_certs().certs {
        // Old systems have some that nobody can read.
        if let Ok(certificate) = Certificate::from_der(certificate.to_vec()) {
            parameters = parameters.add_root_certificate(certificate);
        }
    }
    parameters.build_rustls().map_err(failed)
}

/// An error with what led to it, as the first line alone says little.
fn explain(error: &lettre::transport::smtp::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text = format!("{text}: {cause_text}");
        }
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> MailSettings {
        MailSettings {
            host: "smtp.example.com".into(),
            port: 587,
            security: MailSecurity::Starttls,
            username: Some("backup".into()),
            password: Some("secret".into()),
            from: "backup@example.com".into(),
            to: vec!["admin@example.com".into()],
        }
    }

    #[test]
    fn a_password_is_kept_but_never_told_or_sent_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let mailer = Mailer::new(dir.path());
        assert!(mailer.info().unwrap().is_none() && !mailer.is_set());
        mailer.set(settings()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(mailer.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let info = serde_json::to_string(&mailer.info().unwrap()).unwrap();
        assert!(!info.contains("secret"), "{info}");

        let to = vec!["other@example.com".into()];
        mailer.set(MailSettings { password: None, to, ..settings() }).unwrap();
        assert_eq!(mailer.settings().unwrap().unwrap().password.as_deref(), Some("secret"));
        let elsewhere =
            MailSettings { password: None, host: "smtp.example.org".into(), ..settings() };
        assert!(matches!(mailer.set(elsewhere), Err(MailError::Invalid(_))));
        let plain = MailSettings { password: None, security: MailSecurity::None, ..settings() };
        assert!(matches!(mailer.set(plain), Err(MailError::Invalid(_))));

        mailer.remove().unwrap();
        mailer.remove().unwrap();
        assert!(matches!(mailer.send("a", "b".into()), Err(MailError::NotSet)));
    }

    #[test]
    fn mistakes_are_named_before_anything_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let mailer = Mailer::new(dir.path());
        let wrong = [
            MailSettings { host: "smtp example".into(), ..settings() },
            MailSettings { host: String::new(), ..settings() },
            MailSettings { port: 0, ..settings() },
            MailSettings { from: "backup".into(), ..settings() },
            MailSettings { to: vec![], ..settings() },
            MailSettings { to: vec!["a@example.com\r\nBcc: b@example.com".into()], ..settings() },
            MailSettings { password: None, ..settings() },
            MailSettings { username: None, ..settings() },
            MailSettings { security: MailSecurity::None, ..settings() },
        ];
        for (number, settings) in wrong.into_iter().enumerate() {
            let result = mailer.set(settings);
            assert!(matches!(result, Err(MailError::Invalid(_))), "{number}: {result:?}");
        }
        assert!(!mailer.is_set());
        let local =
            MailSettings { host: "127.0.0.1".into(), security: MailSecurity::None, ..settings() };
        mailer.set(local).unwrap();
    }
}
