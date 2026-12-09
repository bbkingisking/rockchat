//! The server's directory: channels and people anyone logged in can find,
//! whether or not they're in the channel or have talked to the person.
//! Private groups aren't listed: you're invited to those.

use serde::Deserialize;

use crate::room::RoomKind;
use crate::user::User;

/// A channel in the directory.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct DirectoryChannel {
    #[serde(rename = "_id")]
    pub id: String,
    /// The `#handle`.
    pub name: String,
    /// The name shown, when it differs from the handle.
    #[serde(default)]
    pub fname: Option<String>,
    #[serde(rename = "t")]
    pub kind: RoomKind,
    #[serde(default)]
    pub topic: Option<String>,
    /// How many people are in it.
    #[serde(rename = "usersCount", default)]
    pub member_count: Option<u32>,
}

impl DirectoryChannel {
    /// The name to show: `fname` if set, else the handle.
    pub fn display_name(&self) -> &str {
        self.fname
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.name)
    }
}

/// `GET /api/v1/directory`'s answer.
#[derive(Debug, Deserialize)]
pub(crate) struct DirectoryResponse<T> {
    pub result: Vec<T>,
}

/// A person in the directory.
pub type DirectoryUser = User;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_channel() {
        let channel: DirectoryChannel = serde_json::from_value(serde_json::json!({
            "_id": "r1", "name": "general", "fname": "General", "t": "c",
            "topic": "Anything", "usersCount": 42, "ts": "2024-01-01T00:00:00.000Z"
        }))
        .unwrap();
        assert_eq!(channel.display_name(), "General");
        assert_eq!(channel.member_count, Some(42));
        let bare: DirectoryChannel =
            serde_json::from_value(serde_json::json!({ "_id": "r2", "name": "x", "t": "c" }))
                .unwrap();
        assert_eq!(bare.display_name(), "x");
    }
}
