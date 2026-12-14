//! TLS for both connections (REST and the realtime websocket): certificates
//! checked by the operating system, as browsers do, so a company's own
//! certificate authority works once the system trusts it.
//!
//! A server whose certificate the system doesn't trust (self-signed,
//! expired, for another name) can still be trusted, that one certificate
//! only, by its fingerprint: see [`crate::Client::trusting`]. A refused
//! certificate is kept, for the client to show and offer to trust: see
//! [`crate::Client::untrusted_certificate`].

use std::fmt;
use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest as _, Sha256};

use crate::error::Error;

/// A certificate's SHA-256 fingerprint, as browsers show it: two hex digits
/// per byte, uppercase, colons between (`3F:A2:...`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint(String);

impl Fingerprint {
    /// The fingerprint of a certificate, from its DER bytes.
    pub fn of(der: &[u8]) -> Self {
        let digest = Sha256::digest(der);
        let hex: Vec<String> = digest.iter().map(|byte| format!("{byte:02X}")).collect();
        Self(hex.join(":"))
    }

    /// Reads one as written down, with or without colons, in any case.
    /// `None` unless it's 32 bytes of hex.
    pub fn parse(text: &str) -> Option<Self> {
        let hex: String = text
            .chars()
            .filter(|c| !matches!(c, ':' | ' '))
            .collect::<String>()
            .to_ascii_uppercase();
        if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let pairs: Vec<&str> = (0..32).map(|i| &hex[i * 2..i * 2 + 2]).collect();
        Some(Self(pairs.join(":")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A server's certificate that the system didn't trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedCertificate {
    pub fingerprint: Fingerprint,
    /// Why, in words: e.g. "it isn't signed by an authority this system
    /// trusts (it may be self-signed)".
    pub reason: String,
}

/// The TLS setups for one server.
pub(crate) struct Tls {
    /// For REST: HTTP/2 or HTTP/1.1, as the server likes.
    pub rest: ClientConfig,
    /// For the websocket, which needs HTTP/1.1.
    pub websocket: Arc<ClientConfig>,
    /// The last certificate refused, if any.
    pub rejected: Arc<Mutex<Option<UntrustedCertificate>>>,
}

impl fmt::Debug for Tls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tls").finish_non_exhaustive()
    }
}

impl Tls {
    /// The system's checks, and `trusted` besides, if given.
    pub fn new(trusted: Option<Fingerprint>) -> Result<Self, Error> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let platform = rustls_platform_verifier::Verifier::new(provider.clone()).map_err(setup)?;
        let rejected = Arc::new(Mutex::new(None));
        let verifier = Arc::new(Verifier {
            platform,
            trusted,
            rejected: rejected.clone(),
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(setup)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let mut rest = config.clone();
        rest.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Self {
            rest,
            websocket: Arc::new(config),
            rejected,
        })
    }
}

fn setup(error: rustls::Error) -> Error {
    Error::Protocol(format!("TLS setup failed: {error}"))
}

/// The system's verdict, overruled for the one certificate trusted.
#[derive(Debug)]
struct Verifier {
    platform: rustls_platform_verifier::Verifier,
    trusted: Option<Fingerprint>,
    rejected: Arc<Mutex<Option<UntrustedCertificate>>>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let error = match self.platform.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => return Ok(verified),
            Err(error) => error,
        };
        let fingerprint = Fingerprint::of(end_entity);
        if self.trusted.as_ref() == Some(&fingerprint) {
            return Ok(ServerCertVerified::assertion());
        }
        if let Ok(mut rejected) = self.rejected.lock() {
            *rejected = Some(UntrustedCertificate {
                fingerprint,
                reason: reason(&error),
            });
        }
        Err(error)
    }

    // The handshake's signatures are checked as usual, with the
    // certificate's key: trusting a certificate doesn't skip those.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.platform.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.platform.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.platform.supported_verify_schemes()
    }
}

/// Why the system refused a certificate, in words.
fn reason(error: &rustls::Error) -> String {
    match error {
        rustls::Error::InvalidCertificate(error) => match error {
            CertificateError::UnknownIssuer => {
                "it isn't signed by an authority this system trusts (it may be self-signed)".into()
            }
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                "it has expired".into()
            }
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                "it isn't valid yet".into()
            }
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                "it's for another name".into()
            }
            CertificateError::Revoked => "it has been revoked".into(),
            // The system's own words (macOS: "“name” certificate is not
            // trusted: -67843"), without its error number.
            CertificateError::Other(other) => {
                let text = other.to_string();
                match text.rsplit_once(": -") {
                    Some((words, number)) if number.chars().all(|c| c.is_ascii_digit()) => {
                        words.to_owned()
                    }
                    _ => text,
                }
            }
            other => format!("{other:?}"),
        },
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::Fingerprint;

    #[test]
    fn fingerprints() {
        // SHA-256 of "abc".
        let of = Fingerprint::of(b"abc");
        assert_eq!(
            of.as_str(),
            "BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:\
             B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"
        );
        // As written down elsewhere: lowercase, no colons.
        let written = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(Fingerprint::parse(written), Some(of.clone()));
        assert_eq!(Fingerprint::parse(of.as_str()), Some(of));
        assert_eq!(Fingerprint::parse("ba78"), None);
    }
}
