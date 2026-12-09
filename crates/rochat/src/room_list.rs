//! What the sidebar shows, worked out from the server's data: which rooms,
//! in what order, and which have something new. No GPUI here, so it can be
//! tested on its own.

use jiff::Timestamp;
use rocketchat_api::room::{Room, RoomKind, Subscription};

/// One room as the sidebar sees it: the user's subscription to it, plus
/// when its last message was sent (from the room itself).
/// Stored as JSON in the cache, hence `Serialize`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RoomEntry {
    pub subscription: Subscription,
    pub last_message_at: Option<Timestamp>,
    /// A DM's members' user IDs, you included (from the room); empty for
    /// other kinds, and until the room is known.
    pub members: Vec<String>,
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
            let room = rooms.iter().find(|room| room.id == subscription.room_id);
            RoomEntry {
                last_message_at: room.and_then(|room| room.last_message_at),
                members: room.map(|room| room.user_ids.clone()).unwrap_or_default(),
                subscription,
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
            members: Vec::new(),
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
        if !room.user_ids.is_empty() {
            entry.members = room.user_ids.clone();
        }
        sort(entries);
    }
}

/// The user left the room, or it was deleted.
pub fn remove(entries: &mut Vec<RoomEntry>, room_id: &str) {
    entries.retain(|entry| entry.id() != room_id);
}

/// Which rooms the sidebar shows, picked in its tabs: all, or one sort.
/// Remembered between launches (see `Settings::sidebar_tab`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Filter {
    #[default]
    All,
    /// Rooms of many people, public (channels) or private (groups): the
    /// server tells them apart, but people mostly don't.
    Channels,
    Direct,
    Livechat,
    /// Kinds newer than the library.
    Other,
}

impl Filter {
    /// The tab a kind of room is under.
    fn of(kind: RoomKind) -> Self {
        match kind {
            RoomKind::Channel | RoomKind::Group => Filter::Channels,
            RoomKind::Direct => Filter::Direct,
            RoomKind::Livechat => Filter::Livechat,
            RoomKind::Unknown => Filter::Other,
        }
    }

    pub fn shows(self, room: &RoomEntry) -> bool {
        self == Filter::All || self == Filter::of(room.subscription.kind)
    }

    /// Whether any room this filter shows has something unread: its tab
    /// gets a dot.
    pub fn has_news(self, rooms: &[RoomEntry]) -> bool {
        rooms.iter().any(|room| self.shows(room) && room.has_news())
    }
}

/// The filters worth offering, in the tabs' order: all, then each one
/// there are rooms for.
pub fn filters(rooms: &[RoomEntry]) -> Vec<Filter> {
    [
        Filter::All,
        Filter::Channels,
        Filter::Direct,
        Filter::Livechat,
        Filter::Other,
    ]
    .into_iter()
    .filter(|&filter| filter == Filter::All || rooms.iter().any(|room| filter.shows(room)))
    .collect()
}

/// The rooms that match what was typed in the room finder, best first. A
/// room matches if the typed letters appear in its name in order, not
/// necessarily together ("gm" finds "Grace Miller"); for a DM, its
/// username counts too. Ties keep the given order (latest activity first),
/// as does an empty query, which matches everything.
/// `yours` gives your own name for a room (`overrides.rs`), matched too.
pub fn find(
    rooms: &[RoomEntry],
    query: &str,
    yours: impl Fn(&RoomEntry) -> Option<String>,
) -> Vec<RoomEntry> {
    let query: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if query.is_empty() {
        return rooms.to_vec();
    }
    let mut found: Vec<(i32, &RoomEntry)> = rooms
        .iter()
        .filter_map(|room| {
            let display = score(room.name(), &query);
            let username = score(&room.subscription.name, &query);
            let yours = yours(room).and_then(|name| score(&name, &query));
            display.max(username).max(yours).map(|score| (score, room))
        })
        .collect();
    // Stable: equal scores stay in activity order.
    found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    found.into_iter().map(|(_, room)| room.clone()).collect()
}

/// How well `query` (lowercase, no spaces) matches `text`: `None` if its
/// letters don't all appear in order. Letters that start a word, or follow
/// the one before, count for more, so "gm" ranks "Grace Miller" above
/// "Programming".
fn score(text: &str, query: &[char]) -> Option<i32> {
    let text: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let starts_word = |i: usize| i == 0 || !text[i - 1].is_alphanumeric();
    // Whether query[q..] appears in order in text[from..].
    let rest_fits = |q: usize, from: usize| {
        let mut letters = text[from..].iter();
        query[q..].iter().all(|c| letters.any(|t| t == c))
    };

    let mut total = 0;
    let mut at = 0;
    let mut previous: Option<usize> = None;
    for (q, &c) in query.iter().enumerate() {
        let first = (at..text.len()).find(|&i| text[i] == c)?;
        // A later start of a word beats the first match, if the rest of
        // the query still fits after it.
        let chosen = (first..text.len())
            .find(|&i| text[i] == c && starts_word(i) && rest_fits(q + 1, i + 1))
            .unwrap_or(first);
        total += 1;
        if starts_word(chosen) {
            total += 8;
        }
        if previous.is_some_and(|p| p + 1 == chosen) {
            total += 5;
        }
        if chosen == 0 {
            total += 10;
        }
        previous = Some(chosen);
        at = chosen + 1;
    }
    Some(total)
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
    fn filters_only_for_rooms_there_are() {
        let entry = |id, kind| RoomEntry {
            subscription: subscription(id, kind, json!({})),
            last_message_at: None,
            members: Vec::new(),
        };
        let rooms = [entry("dm", "d"), entry("general", "c"), entry("team", "p")];

        // In a fixed order, not the rooms'; no omnichannel tab.
        assert_eq!(
            filters(&rooms),
            [Filter::All, Filter::Channels, Filter::Direct]
        );
        let shown = |filter: Filter| rooms.iter().filter(|r| filter.shows(r)).count();
        assert_eq!(shown(Filter::All), 3);
        assert_eq!(shown(Filter::Channels), 2, "public and private alike");
        assert_eq!(shown(Filter::Direct), 1);
    }

    #[test]
    fn news_from_counts_or_times() {
        let entry = |extra, last_message: Option<&str>| RoomEntry {
            subscription: subscription("r", "p", extra),
            last_message_at: last_message.map(|t| t.parse().unwrap()),
            members: Vec::new(),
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

    #[test]
    fn finds_by_letters_in_order_best_first() {
        let entry = |id: &str, kind, fname: &str| RoomEntry {
            subscription: subscription(id, kind, json!({ "fname": fname })),
            last_message_at: None,
            members: Vec::new(),
        };
        // In activity order.
        let rooms = [
            entry("programming", "p", "Programming"),
            entry("gracem", "d", "Grace Miller"),
            entry("general", "c", "General"),
        ];
        let ids = |query| -> Vec<String> {
            find(&rooms, query, |_| None)
                .iter()
                .map(|r| r.id().to_owned())
                .collect()
        };

        // Starts of words beat letters in the middle.
        assert_eq!(ids("gm"), ["gracem", "programming"]);
        // Your own name for a room counts too.
        let yours = |room: &RoomEntry| (room.id() == "general").then(|| "Watercooler".to_owned());
        assert_eq!(
            find(&rooms, "water", yours)
                .iter()
                .map(|r| r.id())
                .collect::<Vec<_>>(),
            ["general"]
        );
        // Case and spaces don't matter.
        assert_eq!(ids("Gra Mil"), ["gracem"]);
        // A DM's username counts.
        assert_eq!(ids("acem"), ["gracem"]);
        // Letters out of order don't match.
        assert!(ids("mg").iter().all(|id| id != "gracem"));
        // Nothing typed: everything, in activity order.
        assert_eq!(ids(" "), ["programming", "gracem", "general"]);
    }

    #[test]
    fn tabs_know_where_news_is() {
        let entry = |id, kind, unread: u32| RoomEntry {
            subscription: subscription(id, kind, json!({ "unread": unread })),
            last_message_at: None,
            members: Vec::new(),
        };
        let rooms = [entry("dm", "d", 2), entry("general", "c", 0)];
        assert!(Filter::All.has_news(&rooms));
        assert!(Filter::Direct.has_news(&rooms));
        assert!(!Filter::Channels.has_news(&rooms));
    }
}
