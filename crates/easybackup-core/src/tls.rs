//! How a client decides that it is talking to the right server.
//!
//! There are two ways to trust a server, and never a third:
//!
//! - its certificate chains to a public authority and matches the host name, the
//!   way a browser decides; or
//! - its certificate has exactly the SHA-256 fingerprint the user confirmed,
//!   the way SSH decides. This is what makes the self-signed certificate that
//!   `easybackup-server` generates for itself safe to use on a private network.
//!
//! A pinned fingerprint replaces the first rule rather than adding to it, and a
//! failed check happens during the handshake, before any token has been sent.

use std::fmt;
use std::io::{Read, Write};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore,
    SignatureScheme, StreamOwned,
};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};

use crate::error::{Error, Result};

/// SHA-256 of a server's certificate: the same value browsers and `openssl` show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of_certificate(der: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, der);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(digest.as_ref());
        Self(bytes)
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl FromStr for Fingerprint {
    type Err = Error;

    /// Accepts the ways fingerprints get copied around: plain hex, or the
    /// colon- or space-separated upper case that browsers and `openssl` print.
    fn from_str(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        let digits = match trimmed.get(..7) {
            Some(prefix) if prefix.eq_ignore_ascii_case("sha256:") => &trimmed[7..],
            _ => trimmed,
        };
        let digits: String = digits.chars().filter(|c| !matches!(c, ':' | ' ')).collect();
        let mut bytes = [0u8; 32];
        hex::decode_to_slice(digits.to_ascii_lowercase(), &mut bytes).map_err(|_| {
            Error::Config(format!(
                "`{trimmed}` is not a certificate fingerprint (expected 64 hex digits)"
            ))
        })?;
        Ok(Self(bytes))
    }
}

/// What the last handshake showed, for turning a refusal into useful advice.
#[derive(Debug, Clone, Default)]
pub(crate) struct Observed {
    pub fingerprint: Option<Fingerprint>,
    /// Why the certificate was refused, if it was.
    pub refused: Option<String>,
}

#[derive(Debug)]
struct Verifier {
    pinned: Option<Fingerprint>,
    webpki: Arc<WebPkiServerVerifier>,
    observed: Arc<Mutex<Observed>>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fingerprint = Fingerprint::of_certificate(end_entity);
        let result = match self.pinned {
            Some(pinned) if pinned == fingerprint => Ok(ServerCertVerified::assertion()),
            Some(_) => Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
            None => self.webpki.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            ),
        };
        *self.observed.lock().unwrap_or_else(|e| e.into_inner()) = Observed {
            fingerprint: Some(fingerprint),
            refused: result.as_ref().err().map(ToString::to_string),
        };
        result
    }

    // The signatures prove the server holds the certificate's private key. A
    // certificate is public, so without this a pinned one could be replayed.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}

/// The cryptography that both the client and the server use for TLS.
///
/// rustls deprecates `ring` because it lacks post-quantum key exchange, not
/// because it is unsafe. The alternative, `aws-lc-rs`, is a much larger build in
/// C for every platform, so moving to it is a decision of its own.
#[allow(deprecated)]
pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Wraps `https` connections in TLS, checking the server with [`Verifier`].
#[derive(Debug)]
pub(crate) struct TlsConnector {
    config: Arc<ClientConfig>,
}

impl TlsConnector {
    pub fn new(pinned: Option<Fingerprint>, observed: Arc<Mutex<Observed>>) -> Result<Self> {
        let setup = |e: &dyn fmt::Display| Error::other(format!("could not set up TLS: {e}"));

        let provider = crypto_provider();
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(|e| setup(&e))?;
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| setup(&e))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Verifier { pinned, webpki, observed }))
            .with_no_client_auth();
        Ok(Self { config: Arc::new(config) })
    }
}

impl<In: Transport> Connector<In> for TlsConnector {
    type Out = Either<In, TlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> std::result::Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::Tls("no connection to secure"));
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }

        let host = details.uri.host().unwrap_or_default();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let name = ServerName::try_from(host)
            .map_err(|_| ureq::Error::Tls("the server's host name is not valid"))?
            .to_owned();

        let stream = StreamOwned {
            conn: ClientConnection::new(self.config.clone(), name)?,
            sock: TransportAdapter::new(transport.boxed()),
        };
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(TlsTransport { buffers, stream })))
    }
}

pub(crate) struct TlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for TlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsTransport").finish_non_exhaustive()
    }
}

impl Transport for TlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        timeout: NextTimeout,
    ) -> std::result::Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> std::result::Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_parse_however_they_were_copied() {
        let fingerprint = Fingerprint::of_certificate(b"certificate");
        let plain = fingerprint.to_string();
        assert_eq!(plain.len(), 64);

        let upper = plain.to_ascii_uppercase();
        let pairs: Vec<&str> = (0..32).map(|i| &upper[i * 2..i * 2 + 2]).collect();
        for form in [
            plain.clone(),
            format!("  SHA256:{plain}\n"),
            format!("sha256:{}", pairs.join(":")),
            pairs.join(" "),
        ] {
            assert_eq!(form.parse::<Fingerprint>().unwrap(), fingerprint, "{form}");
        }
    }

    #[test]
    fn anything_else_is_not_a_fingerprint() {
        for bad in ["", "abc", "sha256:", &"g".repeat(64), &"a".repeat(63), "ééééééé"] {
            assert!(bad.parse::<Fingerprint>().is_err(), "{bad} should be rejected");
        }
    }
}
