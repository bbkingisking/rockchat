//! Users, as Rocket.Chat returns them in many responses.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A Rocket.Chat user. Only the fields we use; serde ignores the rest of the JSON.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct User {
    /// Server-assigned ID, sent as `_id` (a MongoDB convention).
    #[serde(rename = "_id")]
    pub id: String,
    /// The `@handle`.
    pub username: String,
    /// Display name. Not every user has one.
    pub name: Option<String>,
}

/// Whether a user is around, as they set it or the server worked it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserStatus {
    Online,
    Away,
    Busy,
    Offline,
    /// A status newer than this library.
    #[serde(other)]
    Unknown,
}

impl UserStatus {
    /// The name the REST API uses; `None` for [`UserStatus::Unknown`].
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            UserStatus::Online => Some("online"),
            UserStatus::Away => Some("away"),
            UserStatus::Busy => Some("busy"),
            UserStatus::Offline => Some("offline"),
            UserStatus::Unknown => None,
        }
    }

    /// From the number realtime events use: 0 offline, 1 online, 2 away, 3 busy.
    pub fn from_code(code: u64) -> Self {
        match code {
            0 => UserStatus::Offline,
            1 => UserStatus::Online,
            2 => UserStatus::Away,
            3 => UserStatus::Busy,
            _ => UserStatus::Unknown,
        }
    }
}

/// One user's status, from [`crate::Client::presence`] or a realtime event.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Presence {
    #[serde(rename = "_id")]
    pub user_id: String,
    pub username: String,
    pub status: UserStatus,
}

impl Presence {
    /// From a realtime `user-status` event's `args`: `[userId, username,
    /// code, ...]`. The docs show that list inside another one; accept both.
    pub(crate) fn from_event_args(args: &[Value]) -> Option<Self> {
        let fields = match args {
            [Value::Array(inner)] => inner.as_slice(),
            flat => flat,
        };
        Some(Presence {
            user_id: fields.first()?.as_str()?.to_owned(),
            username: fields.get(1)?.as_str()?.to_owned(),
            status: UserStatus::from_code(fields.get(2)?.as_u64()?),
        })
    }
}

/// `users.presence`'s answer.
#[derive(Deserialize)]
pub(crate) struct PresenceResponse {
    pub users: Vec<Presence>,
}

/// Your own account, as the server has it: what an account page shows and
/// may change. From [`crate::Session::profile`]. (Serializes in a form of
/// its own, for keeping: not the server's.)
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Profile {
    pub id: String,
    /// The `@handle`.
    pub username: String,
    /// Display name, if set.
    pub name: Option<String>,
    /// The account's email address (the first, if it has several), if any.
    pub email: Option<Email>,
    /// A few words about you, if set.
    pub bio: Option<String>,
    /// Another name you go by, if set.
    pub nickname: Option<String>,
    /// Whether the account has a password: accounts made by single sign-on
    /// may not, and can't change one they don't have.
    pub has_password: bool,
    /// Whether 2FA with an authenticator app is on.
    pub two_factor_app: bool,
    /// Whether 2FA with codes by email is on.
    pub two_factor_email: bool,
    /// Changes whenever your picture does; `None` while it's the default.
    pub avatar_etag: Option<String>,
    /// Your roles' ids (`user`, `admin`, ...): see [`Role`].
    pub roles: Vec<String>,
}

/// An email address, and whether its owner confirmed it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Email {
    pub address: String,
    #[serde(default)]
    pub verified: bool,
}

/// `/api/v1/me`, or the `user` the server answers a change with.
#[derive(Deserialize)]
pub(crate) struct RawProfile {
    #[serde(rename = "_id")]
    id: String,
    username: String,
    name: Option<String>,
    #[serde(default)]
    emails: Vec<Email>,
    bio: Option<String>,
    nickname: Option<String>,
    #[serde(default)]
    services: Value,
    #[serde(rename = "avatarETag")]
    avatar_etag: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
}

impl From<RawProfile> for Profile {
    fn from(raw: RawProfile) -> Self {
        let set = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
        let on = |path: &[&str]| {
            path.iter()
                .try_fold(&raw.services, |value, key| value.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        Self {
            has_password: on(&["password", "exists"]),
            two_factor_app: on(&["totp", "enabled"]),
            two_factor_email: on(&["email2fa", "enabled"]),
            id: raw.id,
            username: raw.username,
            name: set(raw.name),
            email: raw.emails.into_iter().next(),
            bio: set(raw.bio),
            nickname: set(raw.nickname),
            avatar_etag: set(raw.avatar_etag),
            roles: raw.roles,
        }
    }
}

/// One of your personal access tokens, as listed: the token itself is only
/// ever given when made or regenerated.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessToken {
    /// Its name, unique among yours: what regenerating and removing go by.
    pub name: String,
    #[serde(rename = "createdAt")]
    pub created_at: jiff::Timestamp,
    /// The token's last few characters (six on 8.9), to tell it apart.
    #[serde(rename = "lastTokenPart")]
    pub last_part: String,
    /// Whether it gets in without 2FA's second check.
    #[serde(rename = "bypassTwoFactor", default)]
    pub ignores_two_factor: bool,
}

/// An export of your data, as [`crate::Session::request_data_export`]
/// found it. The server prepares it in the background (every few minutes),
/// and emails you a link when it's done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataExport {
    /// Requested just now, rather than one from the last day found.
    pub new: bool,
    /// How far the server got: `pending`, `exporting`, `uploading`,
    /// `completed`, ... (or `skipped`, if it gave up on it).
    pub status: String,
    /// When it's ready: where to download it, a path on the server, for
    /// [`crate::Session::download_path`]. It needs your login.
    pub path: Option<String>,
}

impl DataExport {
    pub fn is_ready(&self) -> bool {
        self.path.is_some()
    }
}

/// `users.requestDataDownload`'s answer, reading only what's needed: its
/// `exportOperation` also carries your whole user record.
#[derive(Deserialize)]
pub(crate) struct RawDataExport {
    requested: bool,
    #[serde(rename = "exportOperation")]
    operation: RawExportOperation,
    url: Option<String>,
}

#[derive(Deserialize)]
struct RawExportOperation {
    #[serde(default)]
    status: String,
}

impl From<RawDataExport> for DataExport {
    fn from(raw: RawDataExport) -> Self {
        Self {
            new: raw.requested,
            status: raw.operation.status,
            path: raw.url.filter(|path| !path.is_empty()),
        }
    }
}

/// A role on the server (`admin`, `user`, ...), from `roles.list`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Role {
    /// Its id, which is what a user's `roles` hold (`user`, `admin`, or a
    /// generated one for a custom role).
    #[serde(rename = "_id")]
    pub id: String,
    pub name: String,
    /// "Users must use two-factor authentication": the admin asks everyone
    /// with this role to turn 2FA on. The server only records it (Rocket.Chat
    /// 8.9 enforces nothing); the official web client won't let you in until
    /// you do.
    #[serde(rename = "mandatory2fa", default)]
    pub requires_two_factor: bool,
}

/// Changes to your own account, for [`crate::Session::update_profile`]:
/// each field left `None` stays as it is; an empty string clears it (name,
/// bio, nickname). A new email or password needs a second check (see
/// [`crate::auth::TwoFactorCode`]); a new password also logs out every other
/// session of the account. Its Debug hides the new password.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_password: Option<String>,
}

impl std::fmt::Debug for ProfileChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfileChanges")
            .field("name", &self.name)
            .field("username", &self.username)
            .field("email", &self.email)
            .field("bio", &self.bio)
            .field("nickname", &self.nickname)
            .field(
                "new_password",
                &self.new_password.as_ref().map(|_| "<hidden>"),
            )
            .finish()
    }
}

impl ProfileChanges {
    /// Whether it changes anything.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn profile_from_me() {
        // Trimmed from the test server's /api/v1/me (8.9).
        let raw: super::RawProfile = serde_json::from_value(serde_json::json!({
            "_id": "4YEWWGhWBwRfHrXyv",
            "services": {"email2fa": {"enabled": true}, "password": {"exists": true}},
            "username": "cecco",
            "emails": [{"address": "cecco@example.com", "verified": false}],
            "name": "Cecco",
            "bio": "",
            "settings": {},
            "roles": ["user"],
        }))
        .unwrap();
        let profile = super::Profile::from(raw);
        assert_eq!(profile.username, "cecco");
        assert_eq!(profile.name.as_deref(), Some("Cecco"));
        assert_eq!(profile.email.as_ref().unwrap().address, "cecco@example.com");
        assert!(!profile.email.unwrap().verified);
        assert_eq!(profile.bio, None);
        assert!(profile.has_password && profile.two_factor_email && !profile.two_factor_app);
        assert_eq!(profile.roles, ["user"]);
    }

    #[test]
    fn profile_changes_hide_the_password() {
        let changes = super::ProfileChanges {
            name: Some("Cecco".into()),
            new_password: Some("hunter2".into()),
            ..Default::default()
        };
        let shown = format!("{changes:?}");
        assert!(
            shown.contains("Cecco") && !shown.contains("hunter2"),
            "{shown}"
        );
    }

    #[test]
    fn access_token_from_list() {
        // From the test server's users.getPersonalAccessTokens (8.9).
        let token: super::AccessToken = serde_json::from_value(serde_json::json!({
            "name": "lab-1",
            "createdAt": "2026-12-15T04:23:19.011Z",
            "lastTokenPart": "cKQTbT",
            "bypassTwoFactor": true,
        }))
        .unwrap();
        assert_eq!(token.name, "lab-1");
        assert_eq!(token.last_part, "cKQTbT");
        assert!(token.ignores_two_factor);
        assert_eq!(token.created_at.to_string(), "2026-12-15T04:23:19.011Z");
    }

    #[test]
    fn data_export_from_request() {
        // From the test server's users.requestDataDownload (8.9), trimmed:
        // its exportOperation also holds the whole user, never read.
        let ready: super::RawDataExport = serde_json::from_value(serde_json::json!({
            "requested": false,
            "exportOperation": {"status": "completed", "fullExport": false, "userData": {}},
            "url": "/data-export/JDwL38RZQ6SQKqbap",
            "pendingOperationsBeforeMyRequest": 0,
            "success": true,
        }))
        .unwrap();
        let ready = super::DataExport::from(ready);
        assert!(!ready.new && ready.is_ready());
        assert_eq!(ready.status, "completed");
        let pending: super::RawDataExport = serde_json::from_value(serde_json::json!({
            "requested": true,
            "exportOperation": {"status": "pending"},
            "url": null,
        }))
        .unwrap();
        let pending = super::DataExport::from(pending);
        assert!(pending.new && !pending.is_ready());
    }

    #[test]
    fn role_from_roles_list() {
        // As the test server's roles.list (8.9) gives them; custom roles may
        // lack the flag.
        let roles: Vec<super::Role> = serde_json::from_value(serde_json::json!([
            {"_id": "user", "name": "user", "scope": "Users", "mandatory2fa": true, "protected": true},
            {"_id": "x1", "name": "Helpers", "scope": "Users"},
        ]))
        .unwrap();
        assert!(roles[0].requires_two_factor);
        assert!(!roles[1].requires_two_factor);
    }

    #[test]
    fn profile_changes_send_only_whats_set() {
        let changes = super::ProfileChanges {
            bio: Some(String::new()),
            new_password: Some("x".into()),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&changes).unwrap(),
            serde_json::json!({"bio": "", "newPassword": "x"})
        );
        assert!(super::ProfileChanges::default().is_empty());
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn statuses_by_name_and_number() {
        let body = json!({ "users": [
            { "_id": "a", "username": "alice", "status": "away", "name": "Alice" },
            { "_id": "b", "username": "bob", "status": "invisible" }
        ], "full": true, "success": true });
        let response: PresenceResponse = serde_json::from_value(body).unwrap();
        assert_eq!(response.users[0].status, UserStatus::Away);
        assert_eq!(response.users[1].status, UserStatus::Unknown);
        assert_eq!(UserStatus::from_code(3), UserStatus::Busy);
    }

    #[test]
    fn event_args_flat_or_nested() {
        let expected = Presence {
            user_id: "u".into(),
            username: "rocket.cat".into(),
            status: UserStatus::Online,
        };
        let nested = [json!(["u", "rocket.cat", 1, "In a call"])];
        let flat = [json!("u"), json!("rocket.cat"), json!(1)];
        assert_eq!(Presence::from_event_args(&nested), Some(expected.clone()));
        assert_eq!(Presence::from_event_args(&flat), Some(expected));
        assert_eq!(Presence::from_event_args(&[json!("u")]), None);
    }
}
