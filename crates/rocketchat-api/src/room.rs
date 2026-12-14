//! Rooms the user belongs to.
//!
//! Rocket.Chat separates a *room* (shared by everyone in it) from a user's
//! *subscription* to it (personal: unread count, favorite, hidden). The room list
//! comes from the subscriptions; [`Room`] adds what's shared, like when the
//! last message was sent. Join the two on the room ID.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::timestamp;

/// The kind of room, sent as `t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum RoomKind {
    /// A public channel.
    #[serde(rename = "c")]
    Channel,
    /// A private group.
    #[serde(rename = "p")]
    Group,
    /// A direct message, with one or more people.
    #[serde(rename = "d")]
    Direct,
    /// An omnichannel (customer support) conversation.
    #[serde(rename = "l")]
    Livechat,
    /// A kind newer than this library.
    #[serde(other)]
    Unknown,
}

/// The current user's membership in one room: what a sidebar entry shows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Subscription {
    /// The room's ID (`rid`). Use it for everything about the room itself.
    #[serde(rename = "rid")]
    pub room_id: String,
    #[serde(rename = "t")]
    pub kind: RoomKind,
    /// The room's name; for a direct message, the other user's username.
    pub name: String,
    /// A friendlier name, if any: a channel's display name, or for a direct
    /// message the other user's full name. Often `null`.
    pub fname: Option<String>,
    /// Unread messages, as the server counts them (depends on server settings).
    #[serde(default)]
    pub unread: u32,
    /// Something new happened, even if `unread` is 0 (e.g. in a thread).
    #[serde(default)]
    pub alert: bool,
    /// `false` if the user hid the room from their list.
    #[serde(default = "yes")]
    pub open: bool,
    /// Starred by the user.
    #[serde(rename = "f", default)]
    pub favorite: bool,
    /// When the user last read the room. Compare with
    /// [`Room::last_message_at`] to tell whether there's something new.
    #[serde(rename = "ls", default, deserialize_with = "timestamp::optional")]
    pub last_seen: Option<Timestamp>,
}

impl Subscription {
    /// The name to show: `fname` when there is one, otherwise `name`.
    pub fn display_name(&self) -> &str {
        self.fname.as_deref().unwrap_or(&self.name)
    }
}

/// A room itself, shared by everyone in it. Only what a subscription lacks.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Room {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(rename = "t")]
    pub kind: RoomKind,
    /// When the latest message was sent; `None` if there are no messages yet.
    #[serde(rename = "lm", default, deserialize_with = "timestamp::optional")]
    pub last_message_at: Option<Timestamp>,
    /// A direct room's members' user IDs, you included; empty for other
    /// kinds. A subscription names the other person only by username,
    /// which can change: this is how to know who they are.
    #[serde(rename = "uids", default, skip_serializing_if = "Vec::is_empty")]
    pub user_ids: Vec<String>,
    /// A direct room's members' usernames, in the same order as `user_ids`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usernames: Vec<String>,
}

impl Room {
    /// In a direct room, the other members' user IDs: everyone but `me`.
    /// One for a 1:1, more for a group DM; your own note-to-self has none.
    pub fn others(&self, me: &str) -> impl Iterator<Item = &str> {
        self.user_ids
            .iter()
            .map(String::as_str)
            .filter(move |id| *id != me)
    }
}

/// The room an invite let you into (`POST /api/v1/useInviteToken`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InvitedRoom {
    #[serde(rename = "rid")]
    pub id: String,
    /// The room's name as in its address (`invite-test`).
    pub name: String,
    /// Its display name, when the server keeps one (`fname`).
    #[serde(rename = "fname", default)]
    pub display_name: Option<String>,
    #[serde(rename = "t")]
    pub kind: RoomKind,
}

/// The body of `POST /api/v1/useInviteToken`.
#[derive(Debug, Deserialize)]
pub(crate) struct UseInviteResponse {
    pub room: InvitedRoom,
}

/// The body of `POST /api/v1/validateInviteToken`.
#[derive(Debug, Deserialize)]
pub(crate) struct ValidateInviteResponse {
    pub valid: bool,
}

/// The body of `POST /api/v1/dm.create`.
#[derive(Debug, Deserialize)]
pub(crate) struct DirectRoomResponse {
    pub room: Room,
}

/// The body of `GET /api/v1/rooms.get`.
#[derive(Debug, Deserialize)]
pub(crate) struct RoomsResponse {
    pub update: Vec<Room>,
}

/// The body of `GET /api/v1/subscriptions.get`.
#[derive(Debug, Deserialize)]
pub(crate) struct SubscriptionsResponse {
    pub update: Vec<Subscription>,
}

fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_spec_example() {
        // From rocketchat-openapi/rooms.yaml, `subscriptions.get`.
        let body = json!({
            "update": [{
                "t": "c",
                "ts": "2017-11-25T15:08:17.249Z",
                "name": "general",
                "fname": null,
                "rid": "GENERAL",
                "u": { "_id": "EoyAmF4mxx5HxJHJB", "username": "rocket.cat", "name": "Rocket Cat" },
                "open": true,
                "alert": true,
                "unread": 1,
                "userMentions": 1,
                "groupMentions": 0,
                "_updatedAt": "2017-11-25T15:08:17.249Z",
                "_id": "5ALsG3QhpJfdMpyc8"
            }],
            "remove": [],
            "success": true
        });

        let response: SubscriptionsResponse = serde_json::from_value(body).unwrap();
        let general = &response.update[0];

        assert_eq!(general.room_id, "GENERAL");
        assert_eq!(general.kind, RoomKind::Channel);
        assert_eq!(general.display_name(), "general");
        assert_eq!(general.unread, 1);
        assert!(general.alert && general.open && !general.favorite);
    }

    #[test]
    fn direct_message_shows_full_name() {
        let dm: Subscription = serde_json::from_value(json!({
            "rid": "abc", "t": "d", "name": "alice", "fname": "Alice Example"
        }))
        .unwrap();

        assert_eq!(dm.kind, RoomKind::Direct);
        assert_eq!(dm.display_name(), "Alice Example");
        // Missing fields take their defaults.
        assert_eq!(dm.unread, 0);
        assert!(dm.open);
        assert_eq!(dm.last_seen, None);
    }

    #[test]
    fn room_from_spec_example() {
        // Trimmed from rocketchat-openapi/rooms.yaml, `rooms.get` (its
        // `lastMessage` left out), plus a room with no messages.
        let body = json!({
            "update": [{
                "_id": "GENERAL",
                "ts": "2024-02-14T14:34:49.365Z",
                "t": "c",
                "name": "general",
                "usernames": [],
                "msgs": 55,
                "usersCount": 36,
                "_updatedAt": "2024-07-16T08:49:34.732Z",
                "default": true,
                "lm": "2024-07-11T11:32:11.220Z"
            }, {
                "_id": "empty", "t": "p", "name": "quiet"
            }],
            "remove": [],
            "success": true
        });

        let response: RoomsResponse = serde_json::from_value(body).unwrap();
        let [general, empty] = &response.update[..] else {
            panic!("expected two rooms");
        };

        assert_eq!(general.id, "GENERAL");
        assert_eq!(
            general.last_message_at.map(|t| t.to_string()).as_deref(),
            Some("2024-07-11T11:32:11.22Z")
        );
        assert_eq!(empty.last_message_at, None);
    }

    #[test]
    fn unknown_kind_still_parses() {
        let room: Subscription =
            serde_json::from_value(json!({ "rid": "x", "t": "v", "name": "call" })).unwrap();

        assert_eq!(room.kind, RoomKind::Unknown);
    }

    #[test]
    fn survives_storing() {
        let subscription: Subscription = serde_json::from_value(json!({
            "rid": "r", "t": "d", "name": "bob", "fname": "Bob", "unread": 2,
            "ls": "2026-01-01T00:00:00.000Z", "open": false, "f": true
        }))
        .unwrap();
        let stored = serde_json::to_string(&subscription).unwrap();
        assert_eq!(
            serde_json::from_str::<Subscription>(&stored).unwrap(),
            subscription
        );

        let room: Room =
            serde_json::from_value(json!({ "_id": "r", "t": "x", "lm": null })).unwrap();
        let stored = serde_json::to_string(&room).unwrap();
        assert_eq!(serde_json::from_str::<Room>(&stored).unwrap(), room);
    }

    #[test]
    fn invited_room() {
        // As 8.0 sends it.
        let body = r#"{"room":{"rid":"6b1eb5901b7f6e531473e20d","fname":"invite-test","name":"invite-test","t":"p"},"success":true}"#;
        let response: UseInviteResponse = serde_json::from_str(body).unwrap();

        assert_eq!(
            response.room,
            InvitedRoom {
                id: "6b1eb5901b7f6e531473e20d".into(),
                name: "invite-test".into(),
                display_name: Some("invite-test".into()),
                kind: RoomKind::Group,
            }
        );
    }
}
