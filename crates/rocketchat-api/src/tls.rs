//! TLS for both connections (REST and the realtime websocket): certificates
//! checked by the operating system, as browsers do, so a company's own
//! certificate authority works once the system trusts it.
//!
//! A server whose certificate the system doesn't trust (self-signed,
//! expired, for another name) can still be trusted, that one certificate
//! only, by its fingerprint: see [`crate::Client::trusting`]. A refused
//! certificate is kept, for the client to show and offer to trust: see
//! [`crate::Client::untrusted_certificate`].
//!
//! A server may also ask for a certificate from the client (mutual TLS): a
//! [`ClientIdentity`], read from a PEM or PKCS#12 file. Whether the server
//! asked is kept too, for the client to offer to pick one: see
//! [`crate::Client::client_certificate_requested`].

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rustls::client::ResolvesClientCert;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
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

/// A certificate and its key, for servers that ask the client for one
/// (mutual TLS). Read once from a file, then kept by the app as PEM (see
/// [`ClientIdentity::to_pem`]): the key unencrypted, so wherever it's kept
/// only the user may read it.
pub struct ClientIdentity {
    /// The certificate first, then any of its chain.
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

impl Clone for ClientIdentity {
    fn clone(&self) -> Self {
        Self {
            certs: self.certs.clone(),
            key: self.key.clone_key(),
        }
    }
}

// By hand, so the key never ends up in a log.
impl fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientIdentity")
            .field("subject", &self.subject())
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

/// Why a file didn't give a [`ClientIdentity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityError {
    /// A PKCS#12 file that needs a password to open.
    NeedsPassword,
    /// The password given doesn't open it.
    WrongPassword,
    /// A PEM file whose key is encrypted: not supported (decrypt it, or use
    /// a PKCS#12 file).
    EncryptedKey,
    /// No certificate in it, or no key, or the key isn't the certificate's.
    Incomplete(String),
    /// Neither PEM nor PKCS#12, or damaged.
    Unreadable(String),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdentityError::NeedsPassword => write!(f, "it needs a password"),
            IdentityError::WrongPassword => write!(f, "that password doesn't open it"),
            IdentityError::EncryptedKey => write!(
                f,
                "its key is encrypted, which only works in a .p12 file; decrypt it first"
            ),
            IdentityError::Incomplete(what) | IdentityError::Unreadable(what) => {
                write!(f, "{what}")
            }
        }
    }
}

impl std::error::Error for IdentityError {}

impl ClientIdentity {
    /// From a file's contents: PEM (the certificate, any chain, and an
    /// unencrypted key) or PKCS#12 (`.p12`, `.pfx`), opened with `password`;
    /// none tries an empty one, as some files have.
    pub fn read(contents: &[u8], password: Option<&str>) -> Result<Self, IdentityError> {
        let text_start = contents
            .iter()
            .position(|byte| !byte.is_ascii_whitespace())
            .map_or(&contents[..0], |start| &contents[start..]);
        if text_start.starts_with(b"-----BEGIN") {
            Self::from_pem(contents)
        } else {
            Self::from_pkcs12(contents, password)
        }
    }

    /// From PEM text: the certificate first, then any of its chain, and the
    /// key (PKCS#8, PKCS#1 or SEC1), unencrypted.
    pub fn from_pem(pem: &[u8]) -> Result<Self, IdentityError> {
        if pem
            .windows(b"ENCRYPTED PRIVATE KEY".len())
            .any(|window| window == b"ENCRYPTED PRIVATE KEY")
            || pem
                .windows(b"Proc-Type: 4,ENCRYPTED".len())
                .any(|w| w == b"Proc-Type: 4,ENCRYPTED")
        {
            return Err(IdentityError::EncryptedKey);
        }
        let certs = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                IdentityError::Unreadable(format!("it isn't readable PEM: {error}"))
            })?;
        let key = PrivateKeyDer::from_pem_slice(pem)
            .map_err(|_| IdentityError::Incomplete("it has no private key".into()))?;
        Self::checked(certs, key)
    }

    /// From a PKCS#12 file (`.p12`, `.pfx`), the old encryptions included.
    pub fn from_pkcs12(der: &[u8], password: Option<&str>) -> Result<Self, IdentityError> {
        use p12_keystore::error::Error as P12Error;
        use p12_keystore::{KeyStore, KeyStoreEntry, Pkcs12ImportPolicy};
        let store = KeyStore::from_pkcs12(der, password.unwrap_or(""), Pkcs12ImportPolicy::Strict)
            .map_err(|error| match error {
                P12Error::MacError(_) if password.is_none_or(str::is_empty) => {
                    IdentityError::NeedsPassword
                }
                P12Error::MacError(_) => IdentityError::WrongPassword,
                other => IdentityError::Unreadable(format!(
                    "it isn't a certificate file rockchat can read: {other}"
                )),
            })?;
        let chain = store
            .entries()
            .find_map(|(_, entry)| match entry {
                KeyStoreEntry::PrivateKeyChain(chain) => Some(chain),
                _ => None,
            })
            .ok_or_else(|| IdentityError::Incomplete("it has no private key".into()))?;
        let certs = chain
            .certs()
            .iter()
            .map(|cert| CertificateDer::from(cert.as_der().to_vec()))
            .collect();
        let key = PrivateKeyDer::try_from(chain.key().as_der().to_vec()).map_err(|error| {
            IdentityError::Unreadable(format!("its key isn't readable: {error}"))
        })?;
        Self::checked(certs, key)
    }

    /// A certificate and the key that goes with it, or why not.
    fn checked(
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<Self, IdentityError> {
        if certs.is_empty() {
            return Err(IdentityError::Incomplete("it has no certificate".into()));
        }
        let identity = Self { certs, key };
        identity.certified_key(&provider())?;
        Ok(identity)
    }

    /// For rustls: the chain, and the key ready to sign with.
    fn certified_key(&self, provider: &CryptoProvider) -> Result<CertifiedKey, IdentityError> {
        CertifiedKey::from_der(self.certs.clone(), self.key.clone_key(), provider).map_err(
            |error| match error {
                rustls::Error::InconsistentKeys(_) => {
                    IdentityError::Incomplete("its key isn't the certificate's".into())
                }
                other => IdentityError::Unreadable(format!("its key can't be used: {other}")),
            },
        )
    }

    /// As PEM, to keep: the certificates, then the key, unencrypted.
    pub fn to_pem(&self) -> String {
        let mut pem = String::new();
        for cert in &self.certs {
            pem.push_str(&pem_block("CERTIFICATE", cert.as_ref()));
        }
        let label = match &self.key {
            PrivateKeyDer::Pkcs1(_) => "RSA PRIVATE KEY",
            PrivateKeyDer::Sec1(_) => "EC PRIVATE KEY",
            _ => "PRIVATE KEY",
        };
        pem.push_str(&pem_block(label, self.key.secret_der()));
        pem
    }

    /// Whose certificate it is, e.g. `CN=cecco, O=Example`; empty if it
    /// can't be read.
    pub fn subject(&self) -> String {
        p12_keystore::Certificate::from_der(self.certs[0].as_ref())
            .map(|cert| cert.subject().to_owned())
            .unwrap_or_default()
    }

    /// The certificate's fingerprint.
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(self.certs[0].as_ref())
    }
}

/// One PEM block: Base64 in 64-character lines between the labels.
fn pem_block(label: &str, der: &[u8]) -> String {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    let mut block = format!("-----BEGIN {label}-----\n");
    for line in encoded.as_bytes().chunks(64) {
        block.push_str(std::str::from_utf8(line).unwrap_or_default());
        block.push('\n');
    }
    block.push_str(&format!("-----END {label}-----\n"));
    block
}

fn provider() -> CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// Presents the client certificate, if there is one, to a server that asks;
/// and notes that it asked.
#[derive(Debug)]
struct ClientCertificate {
    key: Option<Arc<CertifiedKey>>,
    asked: Arc<AtomicBool>,
}

impl ResolvesClientCert for ClientCertificate {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        self.asked.store(true, Ordering::Relaxed);
        self.key.clone()
    }

    // Always: so the handshake keeps what it needs to answer a request,
    // even when there's nothing to answer with but "none", and we hear of it.
    fn has_certs(&self) -> bool {
        true
    }
}

/// The TLS setups for one server.
pub(crate) struct Tls {
    /// For REST: HTTP/2 or HTTP/1.1, as the server likes.
    pub rest: ClientConfig,
    /// For the websocket, which needs HTTP/1.1.
    pub websocket: Arc<ClientConfig>,
    /// The last certificate refused, if any.
    pub rejected: Arc<Mutex<Option<UntrustedCertificate>>>,
    /// Whether the server asked for a client certificate.
    pub asked: Arc<AtomicBool>,
}

impl fmt::Debug for Tls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tls").finish_non_exhaustive()
    }
}

impl Tls {
    /// The system's checks, and `trusted` besides, if given; `identity`
    /// for servers that ask for a client certificate.
    pub fn new(
        trusted: Option<Fingerprint>,
        identity: Option<&ClientIdentity>,
    ) -> Result<Self, Error> {
        let provider = Arc::new(provider());
        let key = identity
            .map(|identity| identity.certified_key(&provider).map(Arc::new))
            .transpose()
            .map_err(|error| Error::Protocol(format!("the client certificate: {error}")))?;
        let asked = Arc::new(AtomicBool::new(false));
        let client_certificate = Arc::new(ClientCertificate {
            key,
            asked: asked.clone(),
        });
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
            .with_client_cert_resolver(client_certificate);
        let mut rest = config.clone();
        rest.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Self {
            rest,
            websocket: Arc::new(config),
            rejected,
            asked,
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
    use super::{ClientIdentity, Fingerprint, IdentityError};

    const FILES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/client-certificates/");

    fn file(name: &str) -> Vec<u8> {
        std::fs::read(format!("{FILES}{name}")).unwrap()
    }

    #[test]
    fn client_identity_from_pem_and_pkcs12() {
        let pem = ClientIdentity::read(&file("cecco.pem"), None).unwrap();
        assert!(pem.subject().contains("CN=cecco"), "{}", pem.subject());
        // The same certificate, however it's packed.
        for (name, password) in [
            ("cecco.p12", Some("secret")),
            ("cecco-legacy.p12", Some("secret")),
            ("cecco-nopass.p12", None),
        ] {
            let p12 = ClientIdentity::read(&file(name), password).unwrap();
            assert_eq!(p12.fingerprint(), pem.fingerprint(), "{name}");
        }
        // An RSA key in PKCS#1.
        let bob = ClientIdentity::read(&file("bob.pem"), None).unwrap();
        assert!(bob.subject().contains("CN=bob"));
    }

    #[test]
    fn client_identity_refusals() {
        let p12 = file("cecco.p12");
        assert_eq!(
            ClientIdentity::read(&p12, None).unwrap_err(),
            IdentityError::NeedsPassword
        );
        assert_eq!(
            ClientIdentity::read(&p12, Some("wrong")).unwrap_err(),
            IdentityError::WrongPassword
        );
        assert_eq!(
            ClientIdentity::read(&file("cecco-encrypted.pem"), None).unwrap_err(),
            IdentityError::EncryptedKey
        );
        assert!(matches!(
            ClientIdentity::read(b"not a certificate", None),
            Err(IdentityError::Unreadable(_))
        ));
        // A certificate without its key.
        let pem = String::from_utf8(file("cecco.pem")).unwrap();
        let cert_only = &pem[..pem.find("-----BEGIN PRIVATE KEY").unwrap()];
        assert!(matches!(
            ClientIdentity::read(cert_only.as_bytes(), None),
            Err(IdentityError::Incomplete(_))
        ));
        // Another's key.
        let bob = String::from_utf8(file("bob.pem")).unwrap();
        let mixed = format!(
            "{cert_only}{}",
            &bob[bob.find("-----BEGIN RSA PRIVATE KEY").unwrap()..]
        );
        assert!(matches!(
            ClientIdentity::read(mixed.as_bytes(), None),
            Err(IdentityError::Incomplete(_))
        ));
    }

    #[test]
    fn client_identity_kept_as_pem_reads_back() {
        for (name, password) in [("cecco.p12", Some("secret")), ("bob.pem", None)] {
            let identity = ClientIdentity::read(&file(name), password).unwrap();
            let again = ClientIdentity::from_pem(identity.to_pem().as_bytes()).unwrap();
            assert_eq!(again.fingerprint(), identity.fingerprint());
            assert_eq!(again.to_pem(), identity.to_pem());
        }
    }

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
