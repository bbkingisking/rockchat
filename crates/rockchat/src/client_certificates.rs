//! Client certificates, for servers that ask for one before they let anyone
//! in (mutual TLS): one per server, imported on the login screen from a PEM
//! or PKCS#12 file the user picked. Imported, not pointed at: the certificate
//! and its key are kept as PEM, the key unencrypted, in a file only you can
//! read (mode 0600, in a 0700 folder), the way the saved sessions are, so the
//! picked file may move or go and its password isn't kept anywhere.
//!
//! In `client-certificates/` in the app's data folder (next to
//! `sessions.json`), one file per server: `chat.example.com.pem`, or
//! `host_port.pem` with a port. Not cleared on logout: it's about this
//! machine and the server, not the account. Deleting the file forgets it.

use std::path::PathBuf;

use rocketchat_api::tls::ClientIdentity;

/// The folder, and the file in it for `server`.
fn path(server: &str) -> Option<PathBuf> {
    let host = server
        .split_once("://")
        .map_or(server, |(_, rest)| rest)
        .trim_end_matches('/')
        .replace(['/', ':'], "_");
    Some(
        crate::paths::data_dir()?
            .join("client-certificates")
            .join(format!("{host}.pem")),
    )
}

/// The certificate imported for `server`, if any. A small file: read at once.
pub fn for_server(server: &str) -> Option<ClientIdentity> {
    let path = path(server)?;
    let pem = std::fs::read(&path).ok()?;
    match ClientIdentity::from_pem(&pem) {
        Ok(identity) => {
            log::debug!(
                "client certificates: {server}'s is {} ({})",
                identity.subject(),
                identity.fingerprint()
            );
            Some(identity)
        }
        Err(error) => {
            log::warn!(
                "client certificates: {} is unusable: {error}",
                path.display()
            );
            None
        }
    }
}

/// Keeps `identity` for `server` from now on, instead of any before.
pub fn import(server: &str, identity: &ClientIdentity) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

    let path = path(server).ok_or("this system has no folder for app data")?;
    let failed = |error: std::io::Error| format!("couldn't save it in {}: {error}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(failed)?;
    }
    // Written in full to a new file, made 0600 from the start, then moved
    // over the old one.
    let temporary = path.with_extension("pem.new");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(failed)?;
    file.write_all(identity.to_pem().as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&temporary, &path))
        .map_err(failed)?;
    log::debug!(
        "client certificates: imported {} ({}) for {server}",
        identity.subject(),
        identity.fingerprint()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_file_per_server() {
        let name = |server: &str| {
            super::path(server)
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(name("https://chat.example.com/"), "chat.example.com.pem");
        assert_eq!(name("https://192.168.0.81:3444"), "192.168.0.81_3444.pem");
    }
}
