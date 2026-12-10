//! Remembering logged-in sessions between launches, in the OS's secure storage:
//! the macOS Keychain, or the Secret Service (GNOME Keyring, KWallet, ...) on Linux.
//!
//! One session per server, so switching servers (e.g. to a test server and
//! back) doesn't mean logging in again. Plus a note of the server used last,
//! to restore at launch.
//!
//! Every function here can block, e.g. while macOS asks the user for permission,
//! so call them off the main thread (`cx.background_spawn`).

use keyring::Entry;
use rocketchat_api::Session;
use rocketchat_api::auth::Credentials;
use rocketchat_api::user::User;
use serde::{Deserialize, Serialize};

/// Shown in Keychain Access as "rochat". Each entry's account is a server's
/// URL, or one of the names below.
const SERVICE: &str = "rochat";
/// The URL of the server used last.
const LAST_SERVER: &str = "last-server";
/// Where older versions kept their single session; moved on first use.
const OLD_SINGLE_SESSION: &str = "session";

/// What we save: enough to make authenticated requests without logging in
/// again, and whose they are, to open the app before the server answers.
///
/// No `Debug`, because it holds the auth token.
#[derive(Serialize, Deserialize)]
pub struct SavedSession {
    pub server: String,
    pub user_id: String,
    pub auth_token: String,
    /// Who's logged in, as last seen. Missing in sessions saved before it was kept.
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
    pub fn load(server: &str) -> keyring::Result<Option<Self>> {
        match read(server)? {
            Some(json) => Ok(serde_json::from_str(&json).ok()),
            None => Ok(None),
        }
    }

    /// Saves this session for its server, and notes the server as the last one used.
    pub fn save(&self) -> keyring::Result<()> {
        // Serializing a struct of strings can't fail.
        let json = serde_json::to_string(self).expect("strings always serialize");
        Entry::new(SERVICE, &self.server)?.set_password(&json)?;
        Entry::new(SERVICE, LAST_SERVER)?.set_password(&self.server)
    }

    /// Notes `server` as the last one used, so the app opens it next time.
    pub fn remember_last(server: &str) -> keyring::Result<()> {
        Entry::new(SERVICE, LAST_SERVER)?.set_password(server)
    }

    /// Removes the saved session for `server`. Nothing saved is fine too.
    pub fn delete(server: &str) -> keyring::Result<()> {
        remove(server)
    }

    /// The server used last, if any.
    pub fn last_server() -> keyring::Result<Option<String>> {
        if let Some(server) = read(LAST_SERVER)? {
            return Ok(Some(server));
        }
        // Not saved by this version yet: move an older version's single
        // session to its per-server place, so nobody has to log in again.
        let Some(json) = read(OLD_SINGLE_SESSION)? else {
            return Ok(None);
        };
        let Ok(old) = serde_json::from_str::<SavedSession>(&json) else {
            remove(OLD_SINGLE_SESSION)?;
            return Ok(None);
        };
        old.save()?;
        remove(OLD_SINGLE_SESSION)?;
        Ok(Some(old.server))
    }
}

/// An entry's secret, or `None` if there's no such entry.
fn read(account: &str) -> keyring::Result<Option<String>> {
    match Entry::new(SERVICE, account)?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Deletes an entry. Nothing there is fine too.
fn remove(account: &str) -> keyring::Result<()> {
    match Entry::new(SERVICE, account)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    }
}
