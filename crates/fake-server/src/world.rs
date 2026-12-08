//! The made-up world: users, rooms, messages, and the logged-in user's
//! subscriptions. No web code here; `rest` turns requests into calls on this.
//!
//! Generated from a fixed seed, so every start looks the same.

use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

pub const USERNAME: &str = "tester";
pub const PASSWORD: &str = "password";
pub const TWO_FACTOR_CODE: &str = "123456";
/// A personal access token that always works, for the probe.
pub const PAT: &str = "fake-pat";

pub struct User {
    pub id: String,
    pub username: String,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Channel,
    Group,
    Direct,
}

impl Kind {
    /// Rocket.Chat's one-letter code, `t`.
    pub fn code(self) -> &'static str {
        match self {
            Kind::Channel => "c",
            Kind::Group => "p",
            Kind::Direct => "d",
        }
    }
}

pub struct Room {
    pub id: String,
    pub kind: Kind,
    /// For a DM, the other user's username (or ours, for note-to-self).
    pub name: String,
    /// For a DM, the other user's full name.
    pub fname: Option<String>,
    /// Oldest first.
    pub messages: Vec<Message>,
}

pub struct Message {
    pub id: String,
    pub room_id: String,
    /// Index into `World::users`.
    pub author: usize,
    pub text: String,
    pub sent_at: Timestamp,
    pub edited_at: Option<Timestamp>,
    /// A system message's kind, e.g. `uj`; `rm` once deleted.
    pub system: Option<&'static str>,
    pub thread_id: Option<String>,
    pub attachments: usize,
    pub updated_at: Timestamp,
}

/// The logged-in user's membership in a room.
pub struct Membership {
    pub open: bool,
    pub favorite: bool,
    pub last_seen: Option<Timestamp>,
}

pub struct World {
    /// `users[0]` is the one who logs in.
    pub users: Vec<User>,
    pub rooms: Vec<Room>,
    /// By room ID.
    pub memberships: HashMap<String, Membership>,
    /// Auth tokens that currently work.
    pub tokens: HashSet<String>,
    next_id: u64,
}

impl World {
    pub fn me(&self) -> &User {
        &self.users[0]
    }

    pub fn room(&self, room_id: &str) -> Option<&Room> {
        self.rooms.iter().find(|room| room.id == room_id)
    }

    pub fn room_mut(&mut self, room_id: &str) -> Option<&mut Room> {
        self.rooms.iter_mut().find(|room| room.id == room_id)
    }

    /// A fresh ID in Rocket.Chat's style: 17 letters and digits.
    pub fn new_id(&mut self) -> String {
        self.next_id += 1;
        id_from(self.next_id)
    }

    /// The DM room between us and `username`, made if there isn't one.
    pub fn direct_room(&mut self, username: &str) -> Option<String> {
        let other = self.users.iter().position(|u| u.username == username)?;
        let id = dm_id(&self.users[0].id, &self.users[other].id);
        if self.room(&id).is_none() {
            let room = Room {
                id: id.clone(),
                kind: Kind::Direct,
                name: username.to_owned(),
                fname: Some(self.users[other].name.clone()),
                messages: Vec::new(),
            };
            self.rooms.push(room);
        }
        // Opening a DM un-hides it.
        self.memberships
            .entry(id.clone())
            .or_insert(Membership {
                open: true,
                favorite: false,
                last_seen: None,
            })
            .open = true;
        Some(id)
    }

    /// Adds our message to a room; returns its index there.
    pub fn send(&mut self, room_id: &str, text: &str) -> Option<usize> {
        let id = self.new_id();
        let now = Timestamp::now();
        let room = self.room_mut(room_id)?;
        room.messages.push(Message {
            id,
            room_id: room_id.to_owned(),
            author: 0,
            text: text.to_owned(),
            sent_at: now,
            edited_at: None,
            system: None,
            thread_id: None,
            attachments: 0,
            updated_at: now,
        });
        let index = room.messages.len() - 1;
        // Sending marks the room read, as the real server does.
        self.mark_read(room_id);
        Some(index)
    }

    pub fn mark_read(&mut self, room_id: &str) {
        if let Some(membership) = self.memberships.get_mut(room_id) {
            membership.last_seen = Some(Timestamp::now());
        }
    }

    /// Unread messages: from others, after our last visit.
    pub fn unread(&self, room: &Room) -> usize {
        let last_seen = self.memberships.get(&room.id).and_then(|m| m.last_seen);
        room.messages
            .iter()
            .filter(|m| m.author != 0 && m.system.is_none())
            .filter(|m| last_seen.is_none_or(|seen| m.sent_at > seen))
            .count()
    }

    // JSON, shaped like the real server's.

    pub fn user_json(&self, index: usize) -> Value {
        let user = &self.users[index];
        json!({ "_id": user.id, "username": user.username, "name": user.name })
    }

    pub fn message_json(&self, message: &Message) -> Value {
        let mut json = json!({
            "_id": message.id,
            "rid": message.room_id,
            "msg": message.text,
            "ts": iso(message.sent_at),
            "u": self.user_json(message.author),
            "_updatedAt": iso(message.updated_at),
            "mentions": [],
            "channels": [],
        });
        if let Some(system) = message.system {
            json["t"] = json!(system);
        }
        if let Some(edited_at) = message.edited_at {
            json["editedAt"] = json!(iso(edited_at));
            json["editedBy"] = json!({ "_id": self.me().id, "username": self.me().username });
        }
        if let Some(thread_id) = &message.thread_id {
            json["tmid"] = json!(thread_id);
        }
        if message.attachments > 0 {
            let attachment =
                json!({ "title": "photo.png", "image_url": "/file-upload/fake/photo.png" });
            json["attachments"] = json!(vec![attachment; message.attachments]);
        }
        json
    }

    pub fn subscription_json(&self, room: &Room) -> Option<Value> {
        let membership = self.memberships.get(&room.id)?;
        let unread = self.unread(room);
        let mut json = json!({
            "_id": format!("sub-{}", room.id),
            "rid": room.id,
            "t": room.kind.code(),
            "name": room.name,
            "fname": room.fname,
            "u": { "_id": self.me().id, "username": self.me().username },
            "open": membership.open,
            "f": membership.favorite,
            "unread": unread,
            "alert": unread > 0,
            "userMentions": 0,
            "groupMentions": 0,
            "ts": iso(room.messages.first().map_or_else(Timestamp::now, |m| m.sent_at)),
            "_updatedAt": iso(Timestamp::now()),
        });
        if let Some(last_seen) = membership.last_seen {
            json["ls"] = json!(iso(last_seen));
        }
        Some(json)
    }

    pub fn room_json(&self, room: &Room) -> Value {
        let mut json = json!({
            "_id": room.id,
            "t": room.kind.code(),
            "msgs": room.messages.len(),
            "_updatedAt": iso(Timestamp::now()),
        });
        if room.kind == Kind::Direct {
            json["usernames"] = json!([self.me().username, room.name]);
        } else {
            json["name"] = json!(room.name);
        }
        if let Some(last) = room.messages.iter().rev().find(|m| m.system != Some("rm")) {
            json["lm"] = json!(iso(last.sent_at));
        }
        json
    }
}

/// How the real server writes times: always three decimals.
pub fn iso(timestamp: Timestamp) -> String {
    timestamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// A DM's room ID: both users' IDs, in sorted order, as Rocket.Chat does.
fn dm_id(a: &str, b: &str) -> String {
    if a <= b {
        format!("{a}{b}")
    } else {
        format!("{b}{a}")
    }
}

fn id_from(n: u64) -> String {
    const CHARS: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTWXYZabcdefghijkmnopqrstuvwxyz";
    let mut x = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (0..17)
        .map(|_| {
            x = x.rotate_left(7).wrapping_mul(0x2545_F491_4F6C_DD1D);
            CHARS[(x % CHARS.len() as u64) as usize] as char
        })
        .collect()
}

/// A tiny random number generator with a fixed seed: the same world every start.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        // xorshift64
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// 0..n
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const FIRST_NAMES: &[&str] = &[
    "Alice", "Bob", "Carol", "Dave", "Erin", "Frank", "Grace", "Heidi", "Ivan", "Judy", "Mallory",
    "Niaj", "Olivia", "Peggy", "Rupert", "Sybil", "Trent", "Uma", "Victor", "Wendy", "Xavier",
    "Yara", "Zoltan", "Ana", "Björn", "Chloé", "Dmitri", "Eun-ji", "Farah", "Giulia",
];
const LAST_NAMES: &[&str] = &[
    "Smith", "Jones", "Novak", "Ivanova", "García", "Müller", "Kowalski", "Tanaka", "Okafor",
    "Silva", "Nguyen", "O'Brien", "Rossi", "Dubois", "Petrov", "Haddad",
];
const CHANNELS: &[&str] = &["general", "random", "announcements"];
const GROUPS: &[&str] = &[
    "design-team",
    "release-planning",
    "infra",
    "book-club",
    "lunch",
    "support-escalations",
];
const LINES: &[&str] = &[
    "Morning!",
    "Did anyone look at the build failures from last night?",
    "I'll take a look after lunch.",
    "Sounds good to me 👍",
    "Can we move the meeting to 3pm?",
    "Here's the link: https://example.com/docs/getting-started",
    "That's **really** helpful, thanks.",
    "Not sure I follow, could you explain the second part?",
    "Pushed a fix, should be green now.",
    "`cargo test` passes locally for me.",
    "Who's on call this week?",
    "lol",
    "I think the problem is in the retry logic: it never resets the counter after a success.",
    "Let's discuss tomorrow.",
    "Reminder: the office is closed on Friday.",
    "Here's what I found so far:\n- the cache is never invalidated\n- the timeout is too short\n- logs are missing the request ID",
    "Could you review my changes when you have a moment? No rush.",
    "Thanks!",
    "On it.",
    "That was a long one. I spent most of the afternoon reading through the old code, and honestly it makes more sense now than it did when we wrote it. I'll write up a summary and share it here before the end of the week so everyone can comment.",
];

/// Builds the world from the fixed seed.
pub fn generate() -> World {
    let mut dice = Dice(0x5EED_CAFE_F00D_1234);
    let mut world = World {
        users: Vec::new(),
        rooms: Vec::new(),
        memberships: HashMap::new(),
        tokens: HashSet::new(),
        next_id: 0,
    };

    // Users: us, then 40 others.
    let id = world.new_id();
    world.users.push(User {
        id,
        username: USERNAME.to_owned(),
        name: "Test User".to_owned(),
    });
    for i in 0..40 {
        let first = FIRST_NAMES[i % FIRST_NAMES.len()];
        let last = *dice.pick(LAST_NAMES);
        let id = world.new_id();
        world.users.push(User {
            id,
            username: format!("{}.{}", first.to_lowercase(), i),
            name: format!("{first} {last}"),
        });
    }

    // Rooms: channels, groups, DMs with most others, and note-to-self.
    let mut rooms = Vec::new();
    for &name in CHANNELS {
        rooms.push((Kind::Channel, name.to_owned(), None));
    }
    for &name in GROUPS {
        rooms.push((Kind::Group, name.to_owned(), None));
    }
    for user in &world.users[1..41] {
        rooms.push((Kind::Direct, user.username.clone(), Some(user.name.clone())));
    }
    rooms.push((
        Kind::Direct,
        USERNAME.to_owned(),
        Some("Test User".to_owned()),
    ));

    let now = Timestamp::now();
    let four_months = SignedDuration::from_hours(24 * 120);
    for (kind, name, fname) in rooms {
        let id = match kind {
            Kind::Direct => {
                let other = world.users.iter().position(|u| u.username == name).unwrap();
                dm_id(&world.users[0].id, &world.users[other].id)
            }
            _ => world.new_id(),
        };
        // Some rooms are busy, some quiet, a few empty.
        let count = match dice.below(10) {
            0 => 0,
            1..=5 => 5 + dice.below(40),
            _ => 50 + dice.below(250),
        };
        // Who talks here: us and a few others (DMs: us and them).
        let speakers: Vec<usize> = match kind {
            Kind::Direct => {
                let other = world.users.iter().position(|u| u.username == name).unwrap();
                vec![0, other]
            }
            _ => (0..6).map(|_| dice.below(world.users.len())).collect(),
        };

        // Spread over the last four months, oldest first.
        let mut times: Vec<Timestamp> = (0..count)
            .map(|_| now - four_months.mul_f64(dice.below(10_000) as f64 / 10_000.0))
            .collect();
        times.sort();

        let mut messages: Vec<Message> = Vec::new();
        for sent_at in times {
            let author = *dice.pick(&speakers);
            let mut message = Message {
                id: world.new_id(),
                room_id: id.clone(),
                author,
                text: dice.pick(LINES).to_string(),
                sent_at,
                edited_at: None,
                system: None,
                thread_id: None,
                attachments: 0,
                updated_at: sent_at,
            };
            match dice.below(100) {
                0..=2 if kind != Kind::Direct => {
                    // "User joined" / "user added": the text is the username.
                    message.system = Some(if dice.chance(50) { "uj" } else { "au" });
                    message.text = world.users[author].username.clone();
                }
                3 => {
                    message.system = Some("rm");
                    message.text = String::new();
                    message.edited_at = Some(sent_at + SignedDuration::from_mins(2));
                }
                4..=8 => {
                    message.attachments = 1;
                    if dice.chance(50) {
                        message.text = String::new();
                    }
                }
                9..=12 => message.edited_at = Some(sent_at + SignedDuration::from_mins(1)),
                13..=16 if !messages.is_empty() => {
                    let parent = &messages[dice.below(messages.len())];
                    message.thread_id = Some(parent.id.clone());
                }
                _ => {}
            }
            messages.push(message);
        }

        // Our last visit: mostly up to date, sometimes behind, sometimes never.
        let last_seen = match (messages.last(), dice.below(10)) {
            (None, _) | (_, 0) => None,
            (Some(_), 1..=2) => {
                let behind = messages.len().min(1 + dice.below(8));
                Some(messages[messages.len() - behind].sent_at - SignedDuration::from_secs(1))
            }
            (Some(last), _) => Some(last.sent_at + SignedDuration::from_secs(5)),
        };
        world.memberships.insert(
            id.clone(),
            Membership {
                open: !dice.chance(8),
                favorite: dice.chance(5),
                last_seen,
            },
        );
        world.rooms.push(Room {
            id,
            kind,
            name,
            fname,
            messages,
        });
    }
    world.tokens.insert(PAT.to_owned());
    world
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_world_every_time() {
        let (a, b) = (generate(), generate());
        assert_eq!(a.rooms.len(), b.rooms.len());
        assert_eq!(a.me().id, b.me().id);
        assert_eq!(a.rooms[5].messages.len(), b.rooms[5].messages.len());
    }

    #[test]
    fn times_look_like_the_real_server() {
        let at: Timestamp = "2026-12-08T21:06:30.4Z".parse().unwrap();
        assert_eq!(iso(at), "2026-12-08T21:06:30.400Z");
    }

    #[test]
    fn rooms_and_ids() {
        let world = generate();
        assert_eq!(world.rooms.len(), 3 + 6 + 40 + 1);
        assert_eq!(world.me().id.len(), 17);
        // Note-to-self: our ID twice.
        let me = &world.me().id;
        assert!(world.room(&format!("{me}{me}")).is_some());
    }
}
