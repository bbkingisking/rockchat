//! Remembering the logged-in session between launches, in the OS's secure storage:
//! the macOS Keychain, or the Secret Service (GNOME Keyring, KWallet, ...) on Linux.
//!
//! Every function here can block, e.g. while macOS asks the user for permission,
//! so call them off the main thread (`cx.background_spawn`).

use keyring::Entry;
use rocketchat_api::Session;
use rocketchat_api::auth::Credentials;
use serde::{Deserialize, Serialize};

/// Where the entry lives: shown in Keychain Access as "rochat", account "session".
const SERVICE: &str = "rochat";
const ACCOUNT: &str = "session";

/// What we save: enough to make authenticated requests without logging in again.
///
/// No `Debug`, because it holds the auth token.
#[derive(Serialize, Deserialize)]
pub struct SavedSession {
    pub server: String,
    pub user_id: String,
    pub auth_token: String,
}

impl SavedSession {
    pub fn from_session(session: &Session) -> Self {
        let credentials = session.credentials();
        Self {
            server: session.client().server().to_owned(),
            user_id: credentials.user_id.clone(),
            auth_token: credentials.auth_token.clone(),
        }
    }

    pub fn credentials(&self) -> Credentials {
        Credentials {
            user_id: self.user_id.clone(),
            auth_token: self.auth_token.clone(),
        }
    }

    /// The saved session, or `None` if there is none (or it's unreadable garbage).
    pub fn load() -> keyring::Result<Option<Self>> {
        match entry()?.get_password() {
            Ok(json) => Ok(serde_json::from_str(&json).ok()),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self) -> keyring::Result<()> {
        // Serializing a struct of strings can't fail.
        let json = serde_json::to_string(self).expect("strings always serialize");
        entry()?.set_password(&json)
    }

    /// Removes the saved session. Nothing saved is fine too.
    pub fn delete() -> keyring::Result<()> {
        match entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn entry() -> keyring::Result<Entry> {
    Entry::new(SERVICE, ACCOUNT)
}
