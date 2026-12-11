//! Messages in a room.

use crate::attachment::Attachment;
use crate::markup::{self, Block, LinkPreview};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::timestamp;
use crate::user::User;

/// One message, as `*.history` and realtime send it.
///
/// Serializes back to the same shape (with ISO dates), so a stored copy
/// reads in again like one from the server.
///
/// Only the basics are parsed. Things this library doesn't handle yet
/// (attachments, system events, threads) are kept as markers, so a client can
/// at least show that something is there.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Message {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(rename = "rid")]
    pub room_id: String,
    /// The text as typed, Markdown included. Empty for e.g. a file with no caption.
    #[serde(rename = "msg", default)]
    pub text: String,
    /// When it was sent.
    #[serde(rename = "ts", deserialize_with = "timestamp::required")]
    pub sent_at: Timestamp,
    /// When the server last changed it in any way (an edit, a reaction, a
    /// deletion leaving a placeholder...). `None` if the server didn't say.
    /// The newest one seen is where [`crate::Client::sync_messages`] picks up.
    #[serde(
        rename = "_updatedAt",
        default,
        deserialize_with = "timestamp::optional"
    )]
    pub updated_at: Option<Timestamp>,
    /// When it was last edited; `None` if never.
    #[serde(rename = "editedAt", default, deserialize_with = "timestamp::optional")]
    pub edited_at: Option<Timestamp>,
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
    /// For a reply in a thread: whether it was also sent to the room
    /// ("Also send to channel"). Others are only in the thread: see
    /// [`crate::Session::thread_replies`].
    #[serde(rename = "tshow", default, skip_serializing_if = "std::ops::Not::not")]
    pub also_in_room: bool,
    /// For a thread's first message: how many replies it has.
    #[serde(rename = "tcount", default, skip_serializing_if = "Option::is_none")]
    pub reply_count: Option<u32>,
    /// For a thread's first message: when the last reply came.
    #[serde(
        rename = "tlm",
        default,
        deserialize_with = "timestamp::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_reply_at: Option<Timestamp>,
    /// Files, images, link previews, quotes... Kept as sent, so a stored
    /// message keeps them; only counted for now.
    #[serde(default)]
    attachments: Vec<Value>,
    /// The formatting, as the server parsed it: see [`Message::markup`].
    #[serde(default, skip_serializing_if = "Value::is_null")]
    md: Value,
    /// Links in it, with what the server found about them: see
    /// [`Message::link_previews`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    urls: Vec<Value>,
    /// Its reactions, one per emoji, in the order they were first added.
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "reactions")]
    pub reactions: Vec<Reaction>,
}

/// One emoji's reactions to a message.
#[derive(Debug, Clone, PartialEq)]
pub struct Reaction {
    /// The emoji as the server names it, colons included: `:thumbsup:` for
    /// an ordinary emoji (its JoyPixels short name), `:party_parrot:` for a
    /// custom one.
    pub emoji: String,
    /// Who reacted with it, by username, in the order they did.
    pub usernames: Vec<String>,
    /// Their display names, in the same order, when the server sends them
    /// (it does with its "use real name" setting on); else empty.
    pub names: Vec<String>,
}

impl Reaction {
    /// Whether `username` is one of those who reacted.
    pub fn by(&self, username: &str) -> bool {
        self.usernames.iter().any(|u| u == username)
    }
}

/// `reactions` as the server sends it: an object keyed by emoji,
/// `{":thumbsup:": {"usernames": [...], "names": [...]}}`. Read into a
/// list so the order survives (a JSON object's keys have none of their own
/// in serde_json, unless a feature says so), and written back the same way.
mod reactions {
    use super::Reaction;
    use serde::de::{MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize, Serialize)]
    struct Who {
        #[serde(default)]
        usernames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        names: Vec<String>,
    }

    pub fn serialize<S: Serializer>(list: &[Reaction], serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(list.len()))?;
        for reaction in list {
            let who = Who {
                usernames: reaction.usernames.clone(),
                names: reaction.names.clone(),
            };
            map.serialize_entry(&reaction.emoji, &who)?;
        }
        map.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Reaction>, D::Error> {
        struct InOrder;
        impl<'de> Visitor<'de> for InOrder {
            type Value = Vec<Reaction>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object of reactions")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut list = Vec::new();
                while let Some((emoji, who)) = map.next_entry::<String, Who>()? {
                    // The server leaves an emoji with no one when the last
                    // person takes theirs back.
                    if !who.usernames.is_empty() {
                        list.push(Reaction {
                            emoji,
                            usernames: who.usernames,
                            names: who.names,
                        });
                    }
                }
                Ok(list)
            }
        }
        deserializer.deserialize_any(InOrder)
    }
}

impl Message {
    /// How many attachments (files, images, quotes...) the message carries.
    pub fn attachment_count(&self) -> usize {
        self.attachments.len()
    }

    /// The text to show: [`Message::text`] without the links Rocket.Chat
    /// puts at its start when quoting other messages (`[ ](https://...)`,
    /// one per quote, hidden by its own clients). The quotes themselves are
    /// in [`Message::attachments`].
    pub fn shown_text(&self) -> &str {
        without_quote_links(&self.text)
    }

    /// The message's formatting, as the server parsed it (bold, links,
    /// mentions, emoji…). `None` when the server sent none (older servers
    /// and messages): show [`Message::shown_text`] as it is.
    pub fn markup(&self) -> Option<Vec<Block>> {
        let blocks = markup::parse(&self.md);
        (!blocks.is_empty()).then_some(blocks)
    }

    /// Its links, each with the preview the server fetched, if any.
    pub fn link_previews(&self) -> Vec<LinkPreview> {
        self.urls
            .iter()
            .filter_map(LinkPreview::from_json)
            .collect()
    }

    /// The attachments a client can show, in order: see [`Attachment`].
    pub fn attachments(&self) -> Vec<Attachment> {
        self.attachments
            .iter()
            .filter_map(Attachment::from_json)
            .collect()
    }
}

/// `text` without the links that make a message a quote of others
/// (`[ ](https://...)`, one per quote, at its start), as clients show it.
/// A quote of a reply carries the reply's text links and all, so quotes
/// need this as much as messages do.
pub fn without_quote_links(text: &str) -> &str {
    let mut rest_of = text;
    let mut stripped = false;
    loop {
        let rest = rest_of.trim_start();
        // An empty (or blank) label, then a link.
        let Some(after_label) = rest
            .strip_prefix('[')
            .and_then(|r| r.split_once("]("))
            .filter(|(label, _)| label.trim().is_empty())
            .map(|(_, after)| after)
        else {
            // The space after the links is theirs, not the text's.
            return if stripped { rest } else { rest_of };
        };
        let Some((_, after_link)) = after_label.split_once(')') else {
            return rest_of;
        };
        rest_of = after_link;
        stripped = true;
    }
}

/// A new random message ID, in the server's own style (17 characters from
/// an alphabet without look-alikes), for [`crate::Session::send_with_id`].
pub fn new_id() -> String {
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTWXYZabcdefghijkmnopqrstuvwxyz";
    let mut bytes = [0u8; 17];
    // Only fails if the OS has no randomness at all; the time will do then.
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = Timestamp::now().as_nanosecond().to_le_bytes();
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = nanos[i % nanos.len()].wrapping_add(i as u8);
        }
    }
    bytes
        .iter()
        .map(|byte| ALPHABET[*byte as usize % ALPHABET.len()] as char)
        .collect()
}

/// The body of `chat.sendMessage` and `chat.update`.
#[derive(Debug, Deserialize)]
pub(crate) struct MessageResponse {
    pub message: Message,
}

/// The body of `GET /api/v1/{channels,groups,dm}.history`.
#[derive(Debug, Deserialize)]
pub(crate) struct HistoryResponse {
    pub messages: Vec<Message>,
}

/// One page of a thread's replies, from [`crate::Session::thread_replies`].
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadPage {
    /// Oldest first.
    pub replies: Vec<Message>,
    /// How many replies the thread has in all.
    pub total: usize,
}

/// The body of `chat.getThreadMessages`.
#[derive(Debug, Deserialize)]
pub(crate) struct ThreadResponse {
    pub messages: Vec<Message>,
    #[serde(default)]
    pub total: usize,
}

/// What changed in a room since a time, from [`crate::Client::sync_messages`].
#[derive(Debug, Clone, PartialEq)]
pub struct MessageChanges {
    /// Messages sent or changed since then, in no particular order. Replace
    /// any message with the same ID.
    pub updated: Vec<Message>,
    /// Messages deleted outright since then. (Servers that keep a
    /// placeholder for deleted messages list those under `updated`.)
    pub deleted: Vec<DeletedMessage>,
    /// The server has more changes than it sent this time.
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DeletedMessage {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(rename = "_deletedAt", deserialize_with = "timestamp::required")]
    pub deleted_at: Timestamp,
}

#[derive(Deserialize)]
pub(crate) struct SyncResponse {
    pub result: SyncResult,
}

#[derive(Deserialize)]
pub(crate) struct SyncResult {
    #[serde(default)]
    updated: Vec<Message>,
    #[serde(default)]
    deleted: Vec<DeletedMessage>,
    /// Newer servers page their answer; older ones send no cursor.
    cursor: Option<Cursor>,
}

#[derive(Deserialize)]
struct Cursor {
    next: Option<String>,
}

impl From<SyncResult> for MessageChanges {
    fn from(result: SyncResult) -> Self {
        MessageChanges {
            more: result.cursor.is_some_and(|cursor| cursor.next.is_some()),
            updated: result.updated,
            deleted: result.deleted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reactions_keep_their_order_and_survive_storing() {
        // Text, not a `json!` value: a value's keys may already be sorted.
        let text = r#"{
            "_id": "m", "rid": "r", "msg": "hi", "ts": "2024-01-01T00:00:00Z",
            "u": {"_id": "u", "username": "ana"},
            "reactions": {
                ":tada:": {"usernames": ["ben", "me"]},
                ":+1:": {"usernames": ["ana"], "names": ["Ana A."]},
                ":heart:": {"usernames": []}
            }
        }"#;
        let message: Message = serde_json::from_str(text).unwrap();
        let emoji: Vec<&str> = message.reactions.iter().map(|r| r.emoji.as_str()).collect();
        // In order, and the one nobody's left on is gone.
        assert_eq!(emoji, [":tada:", ":+1:"]);
        assert!(message.reactions[0].by("me"));
        assert!(!message.reactions[1].by("me"));
        assert_eq!(message.reactions[1].names, ["Ana A."]);

        let stored = serde_json::to_string(&message).unwrap();
        let again: Message = serde_json::from_str(&stored).unwrap();
        assert_eq!(again, message);
    }

    #[test]
    fn no_reactions_is_fine() {
        let message: Message = serde_json::from_value(json!({
            "_id": "m", "rid": "r", "ts": "2024-01-01T00:00:00Z",
            "u": {"_id": "u", "username": "ana"}, "reactions": null
        }))
        .unwrap();
        assert!(message.reactions.is_empty());
        assert!(
            !serde_json::to_string(&message)
                .unwrap()
                .contains("reactions")
        );
    }

    #[test]
    fn survives_storing() {
        // Realtime's shape (EJSON dates), with everything optional set.
        let message: Message = serde_json::from_value(json!({
            "_id": "m", "rid": "r", "msg": "hi", "t": "uj", "tmid": "t",
            "ts": { "$date": 1481287851555_i64 },
            "_updatedAt": { "$date": 1481287851999_i64 },
            "editedAt": { "$date": 1481287851777_i64 },
            "u": { "_id": "u", "username": "alice", "name": "Alice" },
            "attachments": [{ "title": "photo.png" }]
        }))
        .unwrap();
        let stored = serde_json::to_string(&message).unwrap();
        let back: Message = serde_json::from_str(&stored).unwrap();
        assert_eq!(back, message);
        assert_eq!(back.attachment_count(), 1);
    }

    #[test]
    fn parses_sync_example() {
        // Trimmed from rocketchat-openapi/messaging.yaml, `chat.syncMessages`.
        let body = json!({ "result": {
            "updated": [{
                "_id": "ak3WdaLbf4P7ZW3wQ", "rid": "5qW6ssMFyzWjJev69",
                "u": { "_id": "FWfHnJmcudrCagGDX", "username": "555192857993" },
                "msg": "teste", "ts": "2021-09-24T19:19:47.911Z",
                "_updatedAt": "2021-09-24T19:19:48.048Z"
            }],
            "deleted": [{ "_id": "gone", "_deletedAt": "2021-09-25T00:00:00.000Z" }],
            "cursor": { "next": "abc", "previous": null }
        }, "success": true });
        let response: SyncResponse = serde_json::from_value(body).unwrap();
        let changes = MessageChanges::from(response.result);
        assert_eq!(changes.updated[0].text, "teste");
        assert!(changes.updated[0].updated_at.is_some());
        assert_eq!(changes.deleted[0].id, "gone");
        assert!(changes.more);

        // An older server: no cursor, no deletions.
        let body = json!({ "result": { "updated": [] }, "success": true });
        let response: SyncResponse = serde_json::from_value(body).unwrap();
        assert!(!MessageChanges::from(response.result).more);
    }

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
        assert_eq!(message.edited_at, None);
        assert_eq!(message.attachment_count(), 0);
        // A "user joined" system message: its text is the username.
        assert_eq!(joined.system.as_deref(), Some("uj"));
    }

    #[test]
    fn edited_message_from_spec_example() {
        // Trimmed from rocketchat-openapi/messaging.yaml, `chat.update`
        // (its `urls` and parsed-Markdown `md` left out).
        let body = json!({
            "message": {
                "_id": "vzGBzSwy6jJQDwtZe",
                "rid": "64f0f82c2c26843a68c1f7ba",
                "msg": "Updated list of links! https://google.com",
                "ts": "2023-09-20T17:27:59.945Z",
                "u": { "_id": "rbAXPnMktTFbNpwtJ", "username": "roxie", "name": "test test" },
                "_updatedAt": "2023-09-20T22:22:45.793Z",
                "mentions": [],
                "channels": [],
                "editedAt": "2023-09-20T22:22:45.737Z",
                "editedBy": { "_id": "rbAXPnMktTFbNpwtJ", "username": "roxie" }
            },
            "success": true
        });

        let message = serde_json::from_value::<MessageResponse>(body)
            .unwrap()
            .message;

        assert_eq!(message.author.name.as_deref(), Some("test test"));
        assert_eq!(
            message.edited_at.map(|t| t.to_string()).as_deref(),
            Some("2023-09-20T22:22:45.737Z")
        );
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

    #[test]
    fn quote_links_are_not_shown() {
        let message = |text: &str| -> Message {
            serde_json::from_value(json!({
                "_id": "m", "rid": "r", "msg": text, "ts": "2026-01-01T00:00:00Z",
                "u": { "_id": "u", "username": "ann" },
            }))
            .unwrap()
        };
        let shown = |text| message(text).shown_text().to_owned();
        assert_eq!(
            shown("[ ](https://chat/g?msg=1) yes, agreed"),
            "yes, agreed"
        );
        assert_eq!(
            shown("[ ](https://a?msg=1) [ ](https://a?msg=2)\nboth"),
            "both"
        );
        assert_eq!(shown("[ ](https://a?msg=1)"), "");
        // Real links and brackets stay.
        assert_eq!(shown("[docs](https://a) here"), "[docs](https://a) here");
        assert_eq!(shown("[ ] todo"), "[ ] todo");
        assert_eq!(shown("plain"), "plain");
    }
}
