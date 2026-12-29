//! The server's certificate: one the administrator supplies, or one it makes.
//!
//! A server started without a certificate generates a self-signed one and keeps
//! it in the data directory. Nobody vouches for such a certificate, so clients
//! are given its fingerprint to pin; that is why it is generated once and then
//! reused, never silently replaced.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use easybackup_core::tls::{Fingerprint, crypto_provider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

const CERTIFICATE: &str = "certificate.pem";
const PRIVATE_KEY: &str = "private-key.pem";

#[derive(Debug, Clone)]
pub struct ServerTls {
    pub config: Arc<rustls::ServerConfig>,
    pub fingerprint: Fingerprint,
}

impl ServerTls {
    /// Loads a PEM certificate chain (leaf first) and its private key.
    pub fn load(certificate: &Path, key: &Path) -> Result<Self> {
        let chain = CertificateDer::pem_file_iter(certificate)
            .and_then(|certificates| certificates.collect::<std::result::Result<Vec<_>, _>>())
            .with_context(|| {
                format!("could not read certificates from {}", certificate.display())
            })?;
        let Some(leaf) = chain.first() else {
            bail!("{} contains no certificate", certificate.display());
        };
        let fingerprint = Fingerprint::of_certificate(leaf);
        let key = PrivateKeyDer::from_pem_file(key)
            .with_context(|| format!("could not read a private key from {}", key.display()))?;

        let mut config = rustls::ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .context("the certificate and private key cannot be used together")?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self { config: Arc::new(config), fingerprint })
    }

    /// Loads the self-signed certificate kept in `dir`, creating it the first time.
    pub fn load_or_generate(dir: &Path) -> Result<Self> {
        let certificate = dir.join(CERTIFICATE);
        let key = dir.join(PRIVATE_KEY);
        match (certificate.exists(), key.exists()) {
            (true, true) => {}
            (false, false) => generate(dir, &certificate, &key)?,
            // Replacing it would lock out every client that pinned the old one,
            // so that has to be somebody's decision.
            _ => bail!(
                "{} holds only one of {CERTIFICATE} and {PRIVATE_KEY}. Restore the missing file, \
                 or delete both to generate a new certificate that every client must then trust",
                dir.display()
            ),
        }
        Self::load(&certificate, &key)
    }
}

/// Where the generated certificate lives inside a data directory.
pub fn directory(data: &Path) -> PathBuf {
    data.join("tls")
}

fn generate(dir: &Path, certificate: &Path, key: &Path) -> Result<()> {
    let hostname = easybackup_core::util::hostname();
    let mut names = vec!["localhost".to_string(), "127.0.0.1".into(), "::1".into()];
    // Clients pin the fingerprint, so names only matter to browsers; skip a
    // host name that cannot be written into a certificate.
    if !hostname.is_empty() && hostname.is_ascii() && !names.contains(&hostname) {
        names.push(hostname);
    }

    let mut params = rcgen::CertificateParams::new(names).context("could not name the server")?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, "EasyBackup server");
    let key_pair = rcgen::KeyPair::generate().context("could not generate a private key")?;
    let signed = params.self_signed(&key_pair).context("could not sign the certificate")?;

    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    write_private(key, key_pair.serialize_pem().as_bytes())
        .with_context(|| format!("could not write {}", key.display()))?;
    std::fs::write(certificate, signed.pem())
        .with_context(|| format!("could not write {}", certificate.display()))?;
    // Root may be the first to ask for the fingerprint, before the server, which
    // has an account of its own, has ever run.
    if let Some(data) = dir.parent() {
        for path in [dir, key, certificate] {
            crate::credentials::own_like(path, data)
                .with_context(|| format!("could not change the owner of {}", path.display()))?;
        }
    }
    Ok(())
}

/// Creates the file readable by its owner only from the very first byte.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_generated_certificate_is_kept_between_starts() {
        let dir = tempfile::tempdir().unwrap();
        let tls = directory(dir.path());
        let first = ServerTls::load_or_generate(&tls).unwrap();
        let second = ServerTls::load_or_generate(&tls).unwrap();
        assert_eq!(first.fingerprint, second.fingerprint);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(tls.join(PRIVATE_KEY)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_half_missing_certificate_is_not_silently_replaced() {
        let dir = tempfile::tempdir().unwrap();
        ServerTls::load_or_generate(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join(CERTIFICATE)).unwrap();
        assert!(ServerTls::load_or_generate(dir.path()).is_err());
    }
}
