//! What the sidebar shows, worked out from the server's data: which rooms,
//! in what order, and which have something new. No GPUI here, so it can be
//! tested on its own.

use jiff::Timestamp;
use rocketchat_api::room::{Room, RoomKind, Subscription};

/// One room as the sidebar sees it: the user's subscription to it, plus
/// when its last message was sent (from the room itself).
#[derive(Debug, Clone)]
pub struct RoomEntry {
    pub subscription: Subscription,
    pub last_message_at: Option<Timestamp>,
}

impl RoomEntry {
    pub fn id(&self) -> &str {
        &self.subscription.room_id
    }

    pub fn name(&self) -> &str {
        self.subscription.display_name()
    }

    /// Something the user hasn't read: the server counts unread messages, or
    /// a message came after the user's last visit. Some servers (like ours)
    /// never count, so the times matter.
    pub fn has_news(&self) -> bool {
        if self.subscription.unread > 0 {
            return true;
        }
        match (self.last_message_at, self.subscription.last_seen) {
            (Some(last_message), Some(last_seen)) => last_message > last_seen,
            // Messages, but never opened.
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

/// Joins subscriptions with rooms by room ID, drops hidden rooms, and sorts
/// by activity: the latest message first, then rooms with no messages by name.
pub fn build(subscriptions: Vec<Subscription>, rooms: &[Room]) -> Vec<RoomEntry> {
    let mut entries: Vec<RoomEntry> = subscriptions
        .into_iter()
        // Hidden rooms stay hidden, as in Rocket.Chat itself.
        .filter(|subscription| subscription.open)
        .map(|subscription| {
            let last_message_at = rooms
                .iter()
                .find(|room| room.id == subscription.room_id)
                .and_then(|room| room.last_message_at);
            RoomEntry {
                subscription,
                last_message_at,
            }
        })
        .collect();
    sort(&mut entries);
    entries
}

/// Most recent activity first; rooms with no messages last, by name.
pub fn sort(entries: &mut [RoomEntry]) {
    entries.sort_by(|a, b| {
        // `Some` is greater than `None`, so reversing puts rooms with no
        // messages after the rest.
        b.last_message_at
            .cmp(&a.last_message_at)
            .then_with(|| a.name().to_lowercase().cmp(&b.name().to_lowercase()))
    });
}

/// A subscription was added or changed (realtime): update its room, add it
/// if new, or drop it if now hidden. Keeps the list sorted.
pub fn apply_subscription(entries: &mut Vec<RoomEntry>, subscription: Subscription) {
    let existing = entries
        .iter()
        .position(|entry| entry.id() == subscription.room_id);
    match (existing, subscription.open) {
        (Some(index), true) => entries[index].subscription = subscription,
        (Some(index), false) => {
            entries.remove(index);
        }
        // A room we didn't list: new, or unhidden. Its last-message time
        // comes with the room change that follows.
        (None, true) => entries.push(RoomEntry {
            subscription,
            last_message_at: None,
        }),
        (None, false) => {}
    }
    sort(entries);
}

/// A room changed (realtime), e.g. a new message: take its last-message
/// time. Keeps the list sorted. Rooms we don't list are ignored.
pub fn apply_room(entries: &mut [RoomEntry], room: &Room) {
    if let Some(entry) = entries.iter_mut().find(|entry| entry.id() == room.id) {
        entry.last_message_at = room.last_message_at;
        sort(entries);
    }
}

/// The user left the room, or it was deleted.
pub fn remove(entries: &mut Vec<RoomEntry>, room_id: &str) {
    entries.retain(|entry| entry.id() != room_id);
}

/// Which rooms the sidebar shows: all, or one kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Kind(RoomKind),
}

impl Filter {
    pub fn shows(self, room: &RoomEntry) -> bool {
        match self {
            Filter::All => true,
            Filter::Kind(kind) => room.subscription.kind == kind,
        }
    }
}

/// The order kinds' tabs come in.
const KIND_ORDER: [RoomKind; 5] = [
    RoomKind::Channel,
    RoomKind::Group,
    RoomKind::Direct,
    RoomKind::Livechat,
    RoomKind::Unknown,
];

/// The filters worth offering: all, then each kind there are rooms of.
pub fn filters(rooms: &[RoomEntry]) -> Vec<Filter> {
    let kinds = KIND_ORDER
        .into_iter()
        .filter(|&kind| rooms.iter().any(|room| room.subscription.kind == kind))
        .map(Filter::Kind);
    std::iter::once(Filter::All).chain(kinds).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn subscription(id: &str, kind: &str, extra: serde_json::Value) -> Subscription {
        let mut json = json!({ "rid": id, "t": kind, "name": id });
        for (key, value) in extra.as_object().unwrap() {
            json[key] = value.clone();
        }
        serde_json::from_value(json).unwrap()
    }

    fn room(id: &str, last_message: Option<&str>) -> Room {
        serde_json::from_value(json!({ "_id": id, "t": "p", "lm": last_message })).unwrap()
    }

    #[test]
    fn sorted_by_activity_hidden_dropped() {
        let subscriptions = vec![
            subscription("quiet", "p", json!({})),
            subscription("old", "p", json!({})),
            subscription("new", "d", json!({})),
            subscription("hidden", "p", json!({ "open": false })),
        ];
        let rooms = [
            room("old", Some("2026-01-01T00:00:00Z")),
            room("new", Some("2026-06-01T00:00:00Z")),
            room("quiet", None),
            room("hidden", Some("2026-12-01T00:00:00Z")),
        ];

        let entries = build(subscriptions, &rooms);
        let order: Vec<&str> = entries.iter().map(RoomEntry::id).collect();

        assert_eq!(order, ["new", "old", "quiet"]);
    }

    #[test]
    fn filters_only_for_kinds_there_are() {
        let entry = |id, kind| RoomEntry {
            subscription: subscription(id, kind, json!({})),
            last_message_at: None,
        };
        let rooms = [entry("dm", "d"), entry("general", "c"), entry("team", "c")];

        // In a fixed order, not the rooms' order; no tab for groups.
        assert_eq!(
            filters(&rooms),
            [
                Filter::All,
                Filter::Kind(RoomKind::Channel),
                Filter::Kind(RoomKind::Direct)
            ]
        );
        let shown = |filter: Filter| rooms.iter().filter(|r| filter.shows(r)).count();
        assert_eq!(shown(Filter::All), 3);
        assert_eq!(shown(Filter::Kind(RoomKind::Channel)), 2);
        assert_eq!(shown(Filter::Kind(RoomKind::Group)), 0);
    }

    #[test]
    fn news_from_counts_or_times() {
        let entry = |extra, last_message: Option<&str>| RoomEntry {
            subscription: subscription("r", "p", extra),
            last_message_at: last_message.map(|t| t.parse().unwrap()),
        };
        let at = Some("2026-06-01T00:00:00Z");

        assert!(entry(json!({ "unread": 2 }), None).has_news());
        assert!(entry(json!({ "ls": "2026-05-01T00:00:00Z" }), at).has_news());
        assert!(!entry(json!({ "ls": "2026-07-01T00:00:00Z" }), at).has_news());
        assert!(entry(json!({}), at).has_news(), "never opened");
        assert!(!entry(json!({}), None).has_news(), "no messages at all");
    }

    #[test]
    fn live_changes_keep_the_order() {
        let mut entries = build(
            vec![
                subscription("a", "p", json!({})),
                subscription("b", "d", json!({})),
            ],
            &[
                room("a", Some("2026-06-01T00:00:00Z")),
                room("b", Some("2026-01-01T00:00:00Z")),
            ],
        );
        let order = |entries: &[RoomEntry]| -> Vec<String> {
            entries.iter().map(|e| e.id().to_owned()).collect()
        };

        // A message in "b" moves it to the top.
        apply_room(&mut entries, &room("b", Some("2026-07-01T00:00:00Z")));
        assert_eq!(order(&entries), ["b", "a"]);

        // A new DM arrives, with its room change right after.
        apply_subscription(&mut entries, subscription("c", "d", json!({ "unread": 1 })));
        apply_room(&mut entries, &room("c", Some("2026-08-01T00:00:00Z")));
        assert_eq!(order(&entries), ["c", "b", "a"]);
        assert!(entries[0].has_news());

        // Hiding "b", then leaving "a".
        apply_subscription(
            &mut entries,
            subscription("b", "d", json!({ "open": false })),
        );
        remove(&mut entries, "a");
        assert_eq!(order(&entries), ["c"]);
    }
}
