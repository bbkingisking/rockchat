//! How messages are presented, apart from drawing them: which ones share an
//! author header, and what a removed or system message says. No GPUI here,
//! so it can be tested on its own.

use jiff::SignedDuration;
use jiff::civil::Date;
use rocketchat_api::message::Message;

/// Messages from the same person closer together than this share one header.
const GROUP_GAP: SignedDuration = SignedDuration::from_mins(5);

/// Whether `message` continues `previous`'s group, so it needs no header of
/// its own: same author, soon after, both ordinary messages.
pub fn continues(previous: &Message, message: &Message) -> bool {
    let ordinary = |m: &Message| matches!(body(m), Body::Text { .. } | Body::Removed);
    previous.author.id == message.author.id
        && ordinary(previous)
        && ordinary(message)
        && message.sent_at.duration_since(previous.sent_at) < GROUP_GAP
}

/// What a message says, by kind.
#[derive(Debug, PartialEq, Eq)]
pub enum Body<'a> {
    /// What someone wrote.
    Text { text: &'a str, edited: bool },
    /// Deleted; the server keeps a placeholder.
    Removed,
    /// Something that happened in the room, already put into words.
    Event(String),
}

pub fn body(message: &Message) -> Body<'_> {
    let Some(kind) = message.system.as_deref() else {
        return Body::Text {
            // Without the links Rocket.Chat adds for quotes.
            text: message.shown_text(),
            edited: message.edited_at.is_some(),
        };
    };
    let who = author_name(message);
    let what = &message.text;
    // Rocket.Chat's message types (`t`); the text often names who or what.
    Body::Event(match kind {
        "rm" => return Body::Removed,
        "uj" => format!("{who} joined"),
        "ul" => format!("{who} left"),
        "ujt" => format!("{who} joined the team"),
        "ult" => format!("{who} left the team"),
        "au" => format!("{who} added @{what}"),
        "ru" => format!("{who} removed @{what}"),
        "r" => format!("{who} renamed the room to {what}"),
        "room_changed_topic" => format!("{who} changed the topic to: {what}"),
        "room_changed_description" => format!("{who} changed the description to: {what}"),
        "room_changed_announcement" => format!("{who} changed the announcement to: {what}"),
        "message_pinned" => format!("{who} pinned a message"),
        "discussion-created" => format!("{who} started a discussion: {what}"),
        // Many more exist; say something rather than nothing.
        _ if what.is_empty() => format!("{who}: ({kind})"),
        _ => format!("{who}: {what}"),
    })
}

/// Where a message from realtime goes in a list sorted oldest first.
#[derive(Debug, PartialEq, Eq)]
pub enum Place {
    /// We have it: an edit, or a deletion's placeholder. Replace it.
    Replace(usize),
    /// New: insert it here, after everything sent before it (usually at the end).
    Insert(usize),
}

pub fn place(messages: &[Message], message: &Message) -> Place {
    // Recent messages are the likely match, so look from the end.
    match messages.iter().rposition(|m| m.id == message.id) {
        Some(index) => Place::Replace(index),
        None => Place::Insert(messages.partition_point(|m| m.sent_at <= message.sent_at)),
    }
}

/// What to call `day` in a separator, seen from `today`: "Today",
/// "Yesterday", the weekday within the last week, else the date (with the
/// year if it isn't this one).
pub fn day_label(day: Date, today: Date) -> String {
    let days_ago = day.duration_until(today).as_hours() / 24;
    match days_ago {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        2..=6 => day.strftime("%A").to_string(),
        _ if day.year() == today.year() => day.strftime("%A, %B %-d").to_string(),
        _ => day.strftime("%A, %B %-d, %Y").to_string(),
    }
}

/// Up to two letters for someone without a picture: "Ann Lee" → "AL",
/// "ann.lee" → "A".
pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// The name to show for a message's author: their full name if they have one.
pub fn author_name(message: &Message) -> &str {
    message
        .author
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or(&message.author.username)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(author: &str, at: &str, extra: serde_json::Value) -> Message {
        let mut json = json!({
            "_id": "m", "rid": "r", "msg": "hi", "ts": at,
            "u": { "_id": author, "username": author, "name": format!("{author} name") },
        });
        for (key, value) in extra.as_object().unwrap() {
            json[key] = value.clone();
        }
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn groups_same_author_close_together() {
        let first = message("ann", "2026-12-08T10:00:00Z", json!({}));
        let soon = message("ann", "2026-12-08T10:04:00Z", json!({}));
        let later = message("ann", "2026-12-08T10:06:00Z", json!({}));
        let other = message("bob", "2026-12-08T10:01:00Z", json!({}));
        let joined = message("ann", "2026-12-08T10:01:00Z", json!({ "t": "uj" }));

        assert!(continues(&first, &soon));
        assert!(!continues(&first, &later), "too long after");
        assert!(!continues(&first, &other), "someone else");
        assert!(!continues(&first, &joined), "an event stands alone");
    }

    #[test]
    fn bodies_by_kind() {
        let at = "2026-12-08T10:00:00Z";
        let edited = message("ann", at, json!({ "editedAt": at }));
        let removed = message("ann", at, json!({ "t": "rm", "msg": "", "editedAt": at }));
        let added = message("ann", at, json!({ "t": "au", "msg": "bob" }));

        assert_eq!(
            body(&edited),
            Body::Text {
                text: "hi",
                edited: true
            }
        );
        assert_eq!(body(&removed), Body::Removed);
        assert_eq!(body(&added), Body::Event("ann name added @bob".into()));
    }

    #[test]
    fn places_by_id_then_time() {
        let with_id = |id: &str, at: &str| {
            let mut m = message("ann", at, json!({}));
            m.id = id.to_owned();
            m
        };
        let messages = [
            with_id("a", "2026-12-08T10:00:00Z"),
            with_id("b", "2026-12-08T10:05:00Z"),
        ];

        assert_eq!(
            place(&messages, &with_id("a", "2026-12-08T10:00:00Z")),
            Place::Replace(0)
        );
        assert_eq!(
            place(&messages, &with_id("c", "2026-12-08T10:09:00Z")),
            Place::Insert(2)
        );
        assert_eq!(
            place(&messages, &with_id("d", "2026-12-08T10:01:00Z")),
            Place::Insert(1),
            "late arrival"
        );
    }

    #[test]
    fn day_labels() {
        let today: Date = "2026-12-09".parse().unwrap();
        let label = |day: &str| day_label(day.parse().unwrap(), today);

        assert_eq!(label("2026-12-09"), "Today");
        assert_eq!(label("2026-12-08"), "Yesterday");
        assert_eq!(label("2026-12-04"), "Friday");
        assert_eq!(label("2026-11-30"), "Monday, November 30");
        assert_eq!(label("2025-12-25"), "Thursday, December 25, 2025");
    }

    #[test]
    fn initials_from_names() {
        assert_eq!(initials("Ann Lee"), "AL");
        assert_eq!(initials("ann.lee"), "A");
        assert_eq!(initials("Mary Ann Lee"), "MA");
    }
}
