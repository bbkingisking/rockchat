//! Certificates trusted although the system doesn't trust them (e.g. a
//! self-signed server's), one per server, by fingerprint: the user chose to,
//! on the login screen, when shown it. Kept in `trusted-certificates.yaml` in
//! the settings folder, server address → SHA-256 fingerprint; not cleared on
//! logout, as it's about the server, not the account. Deleting a line takes
//! the trust back.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rocketchat_api::tls::Fingerprint;
use rocketchat_api::{Client, Error};

fn path() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("trusted-certificates.yaml"))
}

/// Server address (`https://chat.example.com`) → fingerprint, as written.
fn read() -> BTreeMap<String, String> {
    path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_saphyr::from_str(&text).ok())
        .unwrap_or_default()
}

/// The certificate trusted for `server`, if any.
pub fn for_server(server: &str) -> Option<Fingerprint> {
    let fingerprint = Fingerprint::parse(read().get(server.trim_end_matches('/'))?)?;
    log::debug!("trusted certificates: {server}'s is {fingerprint}");
    Some(fingerprint)
}

/// Trusts `fingerprint`'s certificate for `server` from now on, instead of
/// any trusted before.
pub fn trust(server: &str, fingerprint: &Fingerprint) {
    let Some(path) = path() else { return };
    let mut trusted = read();
    trusted.insert(
        server.trim_end_matches('/').to_owned(),
        fingerprint.to_string(),
    );
    let written = serde_saphyr::to_string(&trusted)
        .map_err(std::io::Error::other)
        .and_then(|yaml| {
            path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
            std::fs::write(&path, yaml)
        });
    match written {
        Ok(()) => log::debug!("trusted certificates: trusting {fingerprint} for {server}"),
        Err(error) => log::warn!("couldn't save {}: {error}", path.display()),
    }
}

/// A client for `server`, accepting the certificate trusted for it, if
/// any, and presenting the client certificate imported for it, if any (see
/// `client_certificates`).
pub fn client(server: String) -> Result<Client, Error> {
    let trusted = for_server(&server);
    let identity = crate::client_certificates::for_server(&server);
    Client::with_certificates(server, trusted, identity.as_ref())
}
