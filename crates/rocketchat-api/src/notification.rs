//! The server's own notifications: what it decided this user should be told
//! about (a DM, a mention, a room set to notify on everything...), following
//! the user's notification preferences. Arrives over the realtime connection;
//! see [`crate::realtime::Realtime::subscribe_notifications`].

use serde::Deserialize;

use crate::room::RoomKind;

/// One notification, as the server sends it: ready-made title and text, plus
/// which message it's about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// E.g. the room's name, or the sender's for a DM.
    pub title: String,
    /// E.g. "alice: see you at 3", already shortened by the server.
    pub text: String,
    pub room_id: String,
    pub room_kind: Option<RoomKind>,
    /// The room's name, for rooms that have one.
    pub room_name: Option<String>,
    pub message_id: Option<String>,
    /// The thread the message is in, if any.
    pub thread_id: Option<String>,
    pub sender_id: Option<String>,
    pub sender_username: Option<String>,
    pub sender_name: Option<String>,
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    title: String,
    #[serde(default)]
    text: String,
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    rid: String,
    #[serde(rename = "_id")]
    message_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<RoomKind>,
    name: Option<String>,
    tmid: Option<String>,
    sender: Option<Sender>,
}

#[derive(Deserialize)]
struct Sender {
    #[serde(rename = "_id")]
    id: Option<String>,
    username: Option<String>,
    name: Option<String>,
}

impl Notification {
    /// From the stream's JSON; `None` if it isn't one (no payload or room).
    pub(crate) fn from_json(value: serde_json::Value) -> Option<Self> {
        let raw: Raw = serde_json::from_value(value).ok()?;
        let (sender_id, sender_username, sender_name) = raw
            .payload
            .sender
            .map_or((None, None, None), |sender| {
                (sender.id, sender.username, sender.name)
            });
        Some(Self {
            title: raw.title,
            text: raw.text,
            room_id: raw.payload.rid,
            room_kind: raw.payload.kind,
            room_name: raw.payload.name,
            message_id: raw.payload.message_id,
            thread_id: raw.payload.tmid,
            sender_id,
            sender_username,
            sender_name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_direct_message() {
        let notification = Notification::from_json(json!({
            "title": "Alice", "text": "see you at 3",
            "payload": {
                "_id": "m1", "rid": "ROOM", "type": "d", "name": null,
                "sender": { "_id": "u1", "username": "alice", "name": "Alice" },
                "message": { "msg": "see you at 3" }
            }
        }))
        .unwrap();
        assert_eq!(notification.room_id, "ROOM");
        assert_eq!(notification.room_kind, Some(RoomKind::Direct));
        assert_eq!(notification.message_id.as_deref(), Some("m1"));
        assert_eq!(notification.sender_username.as_deref(), Some("alice"));
        assert_eq!(notification.text, "see you at 3");
    }

    #[test]
    fn not_a_notification() {
        assert!(Notification::from_json(json!({ "title": "x" })).is_none());
    }
}
