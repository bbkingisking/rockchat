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

#[cfg(test)]
mod tests {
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
