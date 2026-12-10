//! Remembering logged-in sessions between launches: in a file only you can
//! read (`sessions.json`, mode 0600, in the app's data folder:
//! `~/Library/Application Support/rockchat` on macOS,
//! `~/.local/share/rockchat` on Linux), or, built with the `secret-service`
//! feature (Linux), in the Secret Service (GNOME Keyring, KeePassXC, ...).
//!
//! The file, as quill and others do: the Secret Service is often missing,
//! locked with no way to unlock it, or taken over by something else on a
//! minimal desktop. It keeps the sessions from other users of the machine,
//! though not from programs running as you; on disk, FileVault (or LUKS)
//! encrypts it. Not encrypted by the app: the key would have to be kept
//! somewhere, and a key next to the file guards nothing. (The cache's key
//! is the token itself, hashed: it can't guard the token.)
//!
//! Not the macOS Keychain, which it used to be: it trusts an app by its
//! signature, and asked for the password again after every update anyway.
//!
//! One session per server, so switching servers (e.g. to a test server and
//! back) doesn't mean logging in again. Plus a note of the server used last,
//! to restore at launch.
//!
//! Every function here can block, e.g. while macOS asks the user for permission,
//! so call them off the main thread (`cx.background_spawn`).

use rocketchat_api::Session;
use rocketchat_api::auth::Credentials;
use rocketchat_api::user::User;
use serde::{Deserialize, Serialize};

// The Secret Service if built with it, except in the sandbox: its logins go
// in its own folder, with the file.

fn read(account: &str) -> Result<Option<String>> {
    #[cfg(feature = "secret-service")]
    if !crate::paths::sandboxed() {
        return keyring_store::read(account);
    }
    file_store::read(account)
}

fn write(account: &str, secret: String) -> Result<()> {
    #[cfg(feature = "secret-service")]
    if !crate::paths::sandboxed() {
        return keyring_store::write(account, secret);
    }
    file_store::write(account, secret)
}

fn remove(account: &str) -> Result<()> {
    #[cfg(feature = "secret-service")]
    if !crate::paths::sandboxed() {
        return keyring_store::remove(account);
    }
    file_store::remove(account)
}

/// Each entry's account is a server's URL, or this: where the URL of the
/// server used last is kept.
const LAST_SERVER: &str = "last-server";

/// Why the saved sessions couldn't be read or written.
#[derive(Debug)]
pub struct StoreError(String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What we save: enough to make authenticated requests without logging in
/// again, and whose they are, to open the app before the server answers.
///
/// No `Debug`, because it holds the auth token.
#[derive(Serialize, Deserialize)]
pub struct SavedSession {
    pub server: String,
    pub user_id: String,
    pub auth_token: String,
    /// Who's logged in, as last seen.
    #[serde(default)]
    pub user: Option<User>,
}

impl SavedSession {
    pub fn from_session(session: &Session, user: &User) -> Self {
        let credentials = session.credentials();
        Self {
            server: session.client().server().to_owned(),
            user_id: credentials.user_id.clone(),
            auth_token: credentials.auth_token.clone(),
            user: Some(user.clone()),
        }
    }

    pub fn credentials(&self) -> Credentials {
        Credentials {
            user_id: self.user_id.clone(),
            auth_token: self.auth_token.clone(),
        }
    }

    /// The saved session for `server`, or `None` if there is none (or it's
    /// unreadable garbage). `server` as [`rocketchat_api::Client::server`] gives it.
    pub fn load(server: &str) -> Result<Option<Self>> {
        match read(server)? {
            Some(json) => Ok(serde_json::from_str(&json).ok()),
            None => Ok(None),
        }
    }

    /// Saves this session for its server, and notes the server as the last one used.
    pub fn save(&self) -> Result<()> {
        // Serializing a struct of strings can't fail.
        let json = serde_json::to_string(self).expect("strings always serialize");
        log::debug!("saved session: saving the one for {}", self.server);
        write(&self.server, json)?;
        write(LAST_SERVER, self.server.clone())?;
        log::debug!("saved session: saved");
        Ok(())
    }

    /// Removes the saved session for `server`. Nothing saved is fine too.
    pub fn delete(server: &str) -> Result<()> {
        remove(server)
    }

    /// The server used last, if any.
    pub fn last_server() -> Result<Option<String>> {
        read(LAST_SERVER)
    }
}

/// The Secret Service (the feature; Linux only).
#[cfg(feature = "secret-service")]
mod keyring_store {
    use super::{Result, StoreError};
    use keyring::Entry;

    /// Shown in Seahorse and the like as "rockchat".
    const SERVICE: &str = "rockchat";

    /// How long a Secret Service call may take before it counts as failed:
    /// one that wants an unlock prompt it can't show never answers. Time
    /// enough to type a password into a prompt that does show.
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

    fn failed(error: keyring::Error) -> StoreError {
        StoreError(error.to_string())
    }

    /// An entry's secret, or `None` if there's no such entry.
    pub fn read(account: &str) -> Result<Option<String>> {
        let account = account.to_owned();
        in_time(
            move || match Entry::new(SERVICE, &account)?.get_password() {
                Ok(secret) => Ok(Some(secret)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(error),
            },
        )
    }

    /// Sets an entry's secret, making the entry if need be.
    pub fn write(account: &str, secret: String) -> Result<()> {
        let account = account.to_owned();
        in_time(move || Entry::new(SERVICE, &account)?.set_password(&secret))
    }

    /// Deletes an entry. Nothing there is fine too.
    pub fn remove(account: &str) -> Result<()> {
        let account = account.to_owned();
        in_time(
            move || match Entry::new(SERVICE, &account)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(error),
            },
        )
    }

    /// Runs one call, on a thread of its own, given up on after
    /// [`PATIENCE`] (the thread is left to finish, or not, by itself).
    fn in_time<T: Send + 'static>(
        call: impl FnOnce() -> keyring::Result<T> + Send + 'static,
    ) -> Result<T> {
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || _ = answer.send(call()));
        match answered.recv_timeout(PATIENCE) {
            Ok(result) => result.map_err(failed),
            Err(_) => {
                log::warn!(
                    "saved session: the Secret Service didn't answer in {} s",
                    PATIENCE.as_secs()
                );
                Err(StoreError(
                    "the Secret Service didn't answer (is a keyring running and unlocked?)".into(),
                ))
            }
        }
    }
}

/// A JSON file of account → secret, readable and writable by you only.
/// Unless built with the Secret Service; and always in the sandbox.
mod file_store {
    use super::{Result, StoreError};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// One read-change-write at a time, within the app.
    static LOCK: Mutex<()> = Mutex::new(());

    /// `sessions.json` in the data folder (`~/Library/Application Support/
    /// rockchat`, `~/.local/share/rockchat`): data, not settings, so it
    /// doesn't travel with a synced `~/.config`.
    fn path() -> Result<PathBuf> {
        crate::paths::data_dir()
            .map(|dir| dir.join("sessions.json"))
            .ok_or_else(|| StoreError("there's no folder for rockchat's data".into()))
    }

    fn load() -> Result<BTreeMap<String, String>> {
        let path = path()?;
        match std::fs::read(&path) {
            // Garbage counts as nothing saved: logging in again mends it.
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(StoreError(format!(
                "couldn't read {}: {error}",
                path.display()
            ))),
        }
    }

    /// Writes the whole file anew: to a temporary file made 0600 from the
    /// start (in a 0700 folder), then moved over the old one.
    fn store(entries: &BTreeMap<String, String>) -> Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

        let path = path()?;
        let failed = |error: std::io::Error| {
            StoreError(format!("couldn't write {}: {error}", path.display()))
        };
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(failed)?;
        }
        let temporary = path.with_extension("json.new");
        let json = serde_json::to_vec_pretty(entries).expect("strings always serialize");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(failed)?;
        file.write_all(&json).map_err(failed)?;
        file.sync_all().map_err(failed)?;
        std::fs::rename(&temporary, &path).map_err(failed)
    }

    /// An entry's secret, or `None` if there's no such entry.
    pub fn read(account: &str) -> Result<Option<String>> {
        let _held = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(load()?.remove(account))
    }

    /// Sets an entry's secret, making the entry if need be.
    pub fn write(account: &str, secret: String) -> Result<()> {
        let _held = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut entries = load()?;
        entries.insert(account.to_owned(), secret);
        store(&entries)
    }

    /// Deletes an entry. Nothing there is fine too.
    pub fn remove(account: &str) -> Result<()> {
        let _held = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut entries = load()?;
        if entries.remove(account).is_some() {
            store(&entries)?;
        }
        Ok(())
    }
}
