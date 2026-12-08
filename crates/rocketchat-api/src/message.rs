//! Messages in a room.

use jiff::Timestamp;
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};

use crate::user::User;

/// One message, as `*.history` and (later) realtime send it.
///
/// Only the basics are parsed. Things this library doesn't handle yet
/// (attachments, system events, threads) are kept as markers, so a client can
/// at least show that something is there.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Message {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(rename = "rid")]
    pub room_id: String,
    /// The text as typed, Markdown included. Empty for e.g. a file with no caption.
    #[serde(rename = "msg", default)]
    pub text: String,
    /// When it was sent.
    #[serde(rename = "ts", deserialize_with = "timestamp")]
    pub sent_at: Timestamp,
    /// Who sent it. Only `id`, `username` and `name` are sent with a message.
    #[serde(rename = "u")]
    pub author: User,
    /// Set for system messages, to what happened: e.g. `uj` (user joined),
    /// `ru` (user removed), `room_changed_topic`. `None` for ordinary messages.
    #[serde(rename = "t")]
    pub system: Option<String>,
    /// For a reply in a thread: the ID of the thread's first message.
    #[serde(rename = "tmid")]
    pub thread_id: Option<String>,
    /// Files, images, link previews, quotes... Only counted for now.
    #[serde(default)]
    attachments: Vec<IgnoredAny>,
}

impl Message {
    /// How many attachments (files, images, quotes...) the message carries.
    pub fn attachment_count(&self) -> usize {
        self.attachments.len()
    }
}

/// The body of `GET /api/v1/{channels,groups,dm}.history`.
#[derive(Debug, Deserialize)]
pub(crate) struct HistoryResponse {
    pub messages: Vec<Message>,
}

/// Reads a Rocket.Chat timestamp in either of its two shapes:
/// - REST: an ISO 8601 string, `"2026-12-08T18:47:31.033Z"`;
/// - realtime (Meteor's EJSON): `{"$date": 1796755651033}`, milliseconds since 1970.
fn timestamp<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Shape {
        Iso(Timestamp),
        Ejson {
            #[serde(rename = "$date")]
            millis: i64,
        },
    }

    match Shape::deserialize(deserializer)? {
        Shape::Iso(timestamp) => Ok(timestamp),
        Shape::Ejson { millis } => {
            Timestamp::from_millisecond(millis).map_err(serde::de::Error::custom)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_spec_example() {
        // From rocketchat-openapi/rooms.yaml, `channels.history`.
        let body = json!({
            "messages": [
                {
                    "_id": "AkzpHAvZpdnuchw2a",
                    "rid": "ByehQjC44FwMeiLbX",
                    "msg": "hi",
                    "ts": "2016-12-09T12:50:51.555Z",
                    "u": { "_id": "y65tAmHs93aDChMWu", "username": "testing" },
                    "_updatedAt": "2016-12-09T12:50:51.562Z"
                },
                {
                    "_id": "vkLMxcctR4MuTxreF",
                    "t": "uj",
                    "rid": "ByehQjC44FwMeiLbX",
                    "ts": "2016-12-08T15:41:37.730Z",
                    "msg": "testing2",
                    "u": { "_id": "bRtgdhzM6PD9F8pSx", "username": "testing2" },
                    "groupable": false,
                    "_updatedAt": "2016-12-08T16:03:25.235Z"
                }
            ],
            "success": true
        });

        let response: HistoryResponse = serde_json::from_value(body).unwrap();
        let [message, joined] = &response.messages[..] else {
            panic!("expected two messages");
        };

        assert_eq!(message.text, "hi");
        assert_eq!(message.author.username, "testing");
        assert_eq!(message.sent_at.to_string(), "2016-12-09T12:50:51.555Z");
        assert_eq!(message.system, None);
        assert_eq!(message.attachment_count(), 0);
        // A "user joined" system message: its text is the username.
        assert_eq!(joined.system.as_deref(), Some("uj"));
    }

    #[test]
    fn both_timestamp_shapes_agree() {
        let message = |ts| {
            serde_json::from_value::<Message>(json!({
                "_id": "m", "rid": "r", "ts": ts, "u": { "_id": "u", "username": "alice" }
            }))
            .unwrap()
        };

        let rest = message(json!("2016-12-09T12:50:51.555Z"));
        let realtime = message(json!({ "$date": 1481287851555_i64 }));

        assert_eq!(rest.sent_at, realtime.sent_at);
        // Missing text defaults to empty.
        assert_eq!(rest.text, "");
    }

    #[test]
    fn system_message_with_attachment_and_thread() {
        let message: Message = serde_json::from_value(json!({
            "_id": "m", "rid": "r", "msg": "alice", "t": "uj", "tmid": "parent",
            "ts": "2016-12-09T12:50:51.555Z",
            "u": { "_id": "u", "username": "alice" },
            "attachments": [{ "title": "photo.png", "image_url": "/file-upload/..." }]
        }))
        .unwrap();

        assert_eq!(message.system.as_deref(), Some("uj"));
        assert_eq!(message.thread_id.as_deref(), Some("parent"));
        assert_eq!(message.attachment_count(), 1);
    }
}
