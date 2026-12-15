//! The made-up world: users, rooms, messages, and the logged-in user's
//! subscriptions. No web code here; `rest` turns requests into calls on this.
//!
//! Generated from a fixed seed, so every start looks the same.

use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tokio::sync::broadcast;

pub const USERNAME: &str = "tester";
pub const PASSWORD: &str = "password";
pub const TWO_FACTOR_CODE: &str = "123456";
/// `PASSWORD`'s SHA-256, in hex: how a password comes as a 2FA check.
pub const PASSWORD_SHA256: &str =
    "5e884898da28047151d0e56f8dc6292773603d0d6aabbdd62a11ef721d1542d8";

/// Whether the tester starts with 2FA by app on, so logging in with a
/// password asks for the code too, as the real server does: only with
/// `DUMMY_2FA=1`. It can be turned on and off from the app as well; the
/// "app" always shows `TWO_FACTOR_CODE`.
pub fn two_factor() -> bool {
    std::env::var("DUMMY_2FA").is_ok_and(|value| value == "1")
}
/// Whether the `user` role requires 2FA ("Users must use two-factor
/// authentication"): with `DUMMY_REQUIRE_2FA=1`.
pub fn requires_two_factor() -> bool {
    std::env::var("DUMMY_REQUIRE_2FA").is_ok_and(|value| value == "1")
}
/// Whether the tester may have personal access tokens: all but with
/// `DUMMY_NO_TOKENS=1`.
pub fn access_tokens_allowed() -> bool {
    std::env::var("DUMMY_NO_TOKENS").map_or(true, |value| value != "1")
}
/// Whether the server lets people export their data: all but with
/// `DUMMY_NO_EXPORT=1`.
pub fn data_export() -> bool {
    std::env::var("DUMMY_NO_EXPORT").map_or(true, |value| value != "1")
}
/// Whether the server lets people reset a forgotten password, as real ones
/// do by default: all but with `DUMMY_NO_RESET=1`.
pub fn password_reset() -> bool {
    !std::env::var("DUMMY_NO_RESET").is_ok_and(|value| value == "1")
}
/// Who may sign up, by `DUMMY_SIGN_UP`: anyone (unset), `off`, only with
/// a `secret` link, or anyone but needing an admin's `approval` (never
/// given here) or to `confirm-email` first (never confirmed here).
pub fn sign_up_mode() -> String {
    std::env::var("DUMMY_SIGN_UP").unwrap_or_default()
}
/// Whether new passwords must follow 8.0's default rules, once turned on
/// (`DUMMY_PASSWORD_RULES=1`); by default there are none, as on 8.0.
pub fn password_rules() -> bool {
    std::env::var("DUMMY_PASSWORD_RULES").is_ok_and(|value| value == "1")
}
/// Single sign-on, by `DUMMY_SSO`: none (unset); `1`, a pretend service
/// whose login comes back to the app as a `rocketchat://auth` link, as
/// servers since 8.7 do with the modern OAuth flow on; `old`, the same
/// service on the old flow, which can't reach apps.
pub fn single_sign_on() -> String {
    std::env::var("DUMMY_SSO").unwrap_or_default()
}
/// A personal access token that always works, for the probe.
/// The one invite there is, its link `/invite/dummy-invite`: see
/// [`World::invited_room`].
pub const INVITE: &str = "dummy-invite";
pub const PAT: &str = "dummy-pat";

pub struct User {
    pub id: String,
    pub username: String,
    pub name: String,
    /// "online", "away", "busy" or "offline".
    pub status: &'static str,
}

/// What the tester's account page shows besides the name and username.
pub struct Profile {
    pub email: String,
    pub bio: String,
    pub nickname: String,
    /// A picture set by the tester (its type and bytes), and how many times
    /// it changed, for the `avatarETag`; none: the made-up square.
    pub avatar: Option<(String, Vec<u8>)>,
    pub avatar_changes: u32,
    /// 2FA by app, by email, and the unused backup codes.
    pub app_2fa: bool,
    pub email_2fa: bool,
    pub backup_codes: Vec<String>,
    /// Personal access tokens: name, made at, token, whether it ignores 2FA.
    pub access_tokens: Vec<(String, Timestamp, String, bool)>,
    /// When each export was asked for: HTML, then JSON.
    pub exports: [Option<Timestamp>; 2],
}

/// An account made by signing up.
pub struct SignedUp {
    pub username: String,
    pub email: String,
    pub password: String,
    /// `false` while it awaits an admin's approval.
    pub active: bool,
    /// Whether its email address is confirmed.
    pub confirmed: bool,
}

/// The statuses there are, by the number realtime events use for each.
pub const STATUSES: [&str; 4] = ["offline", "online", "away", "busy"];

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
    /// A thread reply that was also sent to the room ("Also send to
    /// channel"); others are left out of the room's history.
    pub also_in_room: bool,
    pub attachments: usize,
    /// A file the user sent: its ID in `World::uploads`.
    pub upload: Option<String>,
    pub updated_at: Timestamp,
    /// Each emoji (`:name:`) with who reacted (indexes into `World::users`),
    /// in the order they were first added.
    pub reactions: Vec<(String, Vec<usize>)>,
}

/// A file uploaded with `rooms.media`, sent or not yet.
pub struct Upload {
    pub room_id: String,
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub sent: bool,
}

/// The logged-in user's membership in a room.
pub struct Membership {
    pub open: bool,
    pub favorite: bool,
    pub last_seen: Option<Timestamp>,
}

/// Something every websocket connection should hear about.
#[derive(Clone, Debug)]
pub enum Change {
    /// An event on a stream: sent to connections subscribed to it.
    Event {
        collection: &'static str,
        event_name: String,
        args: Value,
    },
    /// Close every connection (the `drop` command).
    Drop,
    /// Go quiet on every connection: no pings, no answers (the `silence` command).
    Silence,
}

pub struct World {
    /// `users[0]` is the one who logs in.
    pub users: Vec<User>,
    pub rooms: Vec<Room>,
    /// By room ID.
    pub memberships: HashMap<String, Membership>,
    /// Files uploaded by the user, by ID.
    pub uploads: HashMap<String, Upload>,
    /// Accounts made by signing up, kept only while the server runs. Logging
    /// in with one works as logging in as `users[0]`: the world is seen
    /// through one pair of eyes.
    pub sign_ups: Vec<SignedUp>,
    /// The rest of the tester's profile; the name and username are in `users[0]`.
    pub profile: Profile,
    /// Auth tokens that currently work. Kept in [`tokens_file`] too, so a
    /// login survives restarting the dummy server, as on a real one.
    tokens: HashSet<String>,
    /// Every websocket connection listens here.
    pub changes: broadcast::Sender<Change>,
    next_id: u64,
    dice: Dice,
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

    /// Whether any room has a message with this ID.
    pub fn has_message(&self, id: &str) -> bool {
        self.rooms
            .iter()
            .any(|room| room.messages.iter().any(|message| message.id == id))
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

    /// The directory's channels whose name has `text` in it, the most
    /// members first: every public channel, whether we're in it or not.
    pub fn directory_channels(&self, text: &str) -> Vec<Value> {
        let text = text.to_lowercase();
        let mut found: Vec<(usize, Value)> = self
            .rooms
            .iter()
            .filter(|room| room.kind == Kind::Channel && room.name.contains(&text))
            .map(|room| {
                // Everyone who wrote there, as its members.
                let mut members: Vec<usize> = room.messages.iter().map(|m| m.author).collect();
                members.sort();
                members.dedup();
                let topic = OUTSIDE_CHANNELS
                    .iter()
                    .find(|(name, _)| *name == room.name)
                    .map_or("", |(_, topic)| topic);
                let json = json!({
                    "_id": room.id,
                    "name": room.name,
                    "fname": room.name,
                    "t": "c",
                    "topic": topic,
                    "usersCount": members.len(),
                    "ts": Dates::Iso.of(Timestamp::now()),
                });
                (members.len(), json)
            })
            .collect();
        found.sort_by_key(|(members, _)| std::cmp::Reverse(*members));
        found.into_iter().map(|(_, json)| json).collect()
    }

    /// The directory's people whose username or name has `text` in it.
    pub fn directory_users(&self, text: &str) -> Vec<Value> {
        let text = text.to_lowercase();
        self.users
            .iter()
            .filter(|user| {
                user.username.contains(&text) || user.name.to_lowercase().contains(&text)
            })
            .map(|user| json!({ "_id": user.id, "username": user.username, "name": user.name }))
            .collect()
    }

    /// Joins a public channel; `false` if there's no such channel.
    /// The room an invite is for, if it's ours: [`INVITE`], for the first
    /// channel we're not in.
    pub fn invited_room(&self, token: &str) -> Option<&Room> {
        if token != INVITE {
            return None;
        }
        let (name, _) = OUTSIDE_CHANNELS.first()?;
        self.rooms.iter().find(|room| room.name == *name)
    }

    pub fn join(&mut self, room_id: &str) -> bool {
        if !self
            .room(room_id)
            .is_some_and(|room| room.kind == Kind::Channel)
        {
            return false;
        }
        self.memberships
            .entry(room_id.to_owned())
            .or_insert(Membership {
                open: true,
                favorite: false,
                last_seen: Some(Timestamp::now()),
            });
        true
    }

    /// We send `text` (as the message `id`, if the client chose one) to a
    /// room; returns its index there.
    pub fn send(&mut self, room_id: &str, id: Option<&str>, text: &str) -> Option<usize> {
        let index = self.add_message(room_id, 0, text)?;
        if let Some(id) = id {
            self.room_mut(room_id)?.messages[index].id = id.to_owned();
        }
        // Sending marks the room read, as the real server does.
        self.mark_read(room_id);
        Some(index)
    }

    /// Someone else writes: in the room named `room` (or a random one we're
    /// in), a random line. Returns what happened, for the terminal.
    pub fn say(&mut self, room: Option<&str>) -> Result<String, String> {
        let me = self.me().id.clone();
        let candidates: Vec<usize> = (0..self.rooms.len())
            .filter(|&i| self.memberships.contains_key(&self.rooms[i].id))
            // Not note-to-self: nobody else writes there.
            .filter(|&i| self.rooms[i].id != format!("{me}{me}"))
            .filter(|&i| room.is_none_or(|name| self.rooms[i].name == name))
            .collect();
        if candidates.is_empty() {
            return Err(format!("no room called {:?}", room.unwrap_or_default()));
        }
        let index = candidates[self.dice.below(candidates.len())];
        let room_id = self.rooms[index].id.clone();
        let author = match self.rooms[index].kind {
            // A DM's other person: the room is named after them.
            Kind::Direct => {
                let name = &self.rooms[index].name;
                self.users
                    .iter()
                    .position(|u| &u.username == name)
                    .unwrap_or(1)
            }
            _ => 1 + self.dice.below(self.users.len() - 1),
        };
        let text = self.dice.pick(LINES).to_string();
        let at = self.add_message(&room_id, author, &text).unwrap();
        self.message_changed(&room_id, at);
        // The real server's default preferences: DMs notify, rooms don't.
        if self.rooms[index].kind == Kind::Direct {
            self.notify(&room_id, at);
        }
        Ok(format!(
            "@{} in {}: {}",
            self.users[author].username,
            self.rooms[index].name,
            text.lines().next().unwrap_or_default()
        ))
    }

    fn add_message(&mut self, room_id: &str, author: usize, text: &str) -> Option<usize> {
        let id = self.new_id();
        let now = Timestamp::now();
        let room = self.room_mut(room_id)?;
        room.messages.push(Message {
            id,
            room_id: room_id.to_owned(),
            author,
            text: text.to_owned(),
            sent_at: now,
            edited_at: None,
            system: None,
            thread_id: None,
            also_in_room: false,
            attachments: 0,
            upload: None,
            updated_at: now,
            reactions: Vec::new(),
        });
        Some(room.messages.len() - 1)
    }

    // Telling the websocket connections, as the real server was seen to:
    // the subscription, the room, then the message itself.

    /// A message was added, edited or deleted.
    pub fn message_changed(&self, room_id: &str, index: usize) {
        self.subscription_changed(room_id, "updated");
        let Some(room) = self.room(room_id) else {
            return;
        };
        let message = self.message_json(&room.messages[index], Dates::Ejson);
        self.announce("stream-room-messages", room_id.to_owned(), json!([message]));
    }

    /// Tells the user about a message, as the real server's notification
    /// stream does (shape as Ruqola reads it).
    fn notify(&self, room_id: &str, index: usize) {
        let Some(room) = self.room(room_id) else {
            return;
        };
        let message = &room.messages[index];
        let sender = &self.users[message.author];
        let direct = room.kind == Kind::Direct;
        let notification = json!({
            "title": if direct { sender.name.clone() } else { format!("#{}", room.name) },
            "text": if direct { message.text.clone() } else { format!("{}: {}", sender.username, message.text) },
            "payload": {
                "_id": message.id,
                "rid": room_id,
                "type": room.kind.code(),
                "name": if direct { None } else { Some(room.name.clone()) },
                "sender": { "_id": sender.id, "username": sender.username, "name": sender.name },
                "message": { "msg": message.text },
            },
        });
        let event = format!("{}/notification", self.me().id);
        self.announce("stream-notify-user", event, json!([notification]));
    }

    /// The user's subscription to a room changed (and so may the room).
    pub fn subscription_changed(&self, room_id: &str, action: &str) {
        let Some(room) = self.room(room_id) else {
            return;
        };
        let me = &self.me().id;
        if let Some(subscription) = self.subscription_json(room, Dates::Ejson) {
            let event = format!("{me}/subscriptions-changed");
            self.announce("stream-notify-user", event, json!([action, subscription]));
        }
        let event = format!("{me}/rooms-changed");
        let room = self.room_json(room, Dates::Ejson);
        self.announce("stream-notify-user", event, json!([action, room]));
    }

    fn announce(&self, collection: &'static str, event_name: String, args: Value) {
        // Nobody listening is fine.
        _ = self.changes.send(Change::Event {
            collection,
            event_name,
            args,
        });
    }

    /// Someone's status changes (the `status` command), and everyone hears.
    pub fn set_status(&mut self, username: &str, status: &str) -> Result<String, String> {
        let Some(code) = STATUSES.iter().position(|&s| s == status) else {
            return Err(format!(
                "no status {status:?}; one of {}",
                STATUSES.join(", ")
            ));
        };
        let Some(user) = self.users.iter_mut().find(|u| u.username == username) else {
            return Err(format!("nobody called {username:?}"));
        };
        user.status = STATUSES[code];
        // As the docs show it: the fields inside another list.
        let args = json!([[user.id, user.username, code, ""]]);
        let what = format!("{username} is {status}");
        self.announce("stream-notify-logged", "user-status".to_owned(), args);
        Ok(what)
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

    /// `/api/v1/me`: the tester, with the profile.
    pub fn me_json(&self) -> Value {
        let mut me = self.user_json(0);
        me["emails"] = json!([{ "address": self.profile.email, "verified": true }]);
        me["bio"] = json!(self.profile.bio);
        me["nickname"] = json!(self.profile.nickname);
        if self.profile.avatar.is_some() {
            me["avatarETag"] = json!(format!("dummy-avatar-{}", self.profile.avatar_changes));
        }
        me["roles"] = json!(["user"]);
        me["services"] = json!({
            "password": { "exists": true },
            "totp": { "enabled": self.profile.app_2fa },
            "email2fa": { "enabled": self.profile.email_2fa },
        });
        me
    }

    pub fn message_json(&self, message: &Message, dates: Dates) -> Value {
        let mut json = json!({
            "_id": message.id,
            "rid": message.room_id,
            "msg": message.text,
            "ts": dates.of(message.sent_at),
            "u": self.user_json(message.author),
            "_updatedAt": dates.of(message.updated_at),
            "mentions": [],
            "channels": [],
        });
        if message.system.is_none() && !message.text.is_empty() {
            // A reply's link to what it quotes is hidden: parse what follows.
            let text = match quoted_id(&message.text) {
                Some(_) => message.text.split_once(") ").map_or("", |(_, rest)| rest),
                None => message.text.as_str(),
            };
            json["md"] = crate::markup::parse(text);
            let urls = crate::markup::urls(text);
            if urls.as_array().is_some_and(|urls| !urls.is_empty()) {
                json["urls"] = urls;
            }
        }
        if let Some(system) = message.system {
            json["t"] = json!(system);
        }
        if !message.reactions.is_empty() {
            let mut reactions = serde_json::Map::new();
            for (emoji, who) in &message.reactions {
                let usernames: Vec<&str> = who
                    .iter()
                    .map(|&u| self.users[u].username.as_str())
                    .collect();
                reactions.insert(emoji.clone(), json!({ "usernames": usernames }));
            }
            json["reactions"] = Value::Object(reactions);
        }
        if let Some(edited_at) = message.edited_at {
            json["editedAt"] = dates.of(edited_at);
            json["editedBy"] = json!({ "_id": self.me().id, "username": self.me().username });
        }
        if let Some(thread_id) = &message.thread_id {
            json["tmid"] = json!(thread_id);
            if message.also_in_room {
                json["tshow"] = json!(true);
            }
        }
        // A thread's first message: how many replies, and the last one's time.
        let replies: Vec<&Message> = self
            .room(&message.room_id)
            .map(|room| {
                room.messages
                    .iter()
                    .filter(|m| m.thread_id.as_deref() == Some(message.id.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(last) = replies.last() {
            json["tcount"] = json!(replies.len());
            json["tlm"] = dates.of(last.sent_at);
        }
        if let Some(upload) = message
            .upload
            .as_ref()
            .and_then(|id| Some((id, self.uploads.get(id)?)))
        {
            json["attachments"] = json!([crate::files::uploaded(upload.0, upload.1)]);
        }
        if message.attachments > 0 {
            // Something to quote, if it comes to that: the message before.
            let before = self
                .rooms
                .iter()
                .find(|room| room.id == message.room_id)
                .and_then(|room| {
                    room.messages.iter().rev().find(|m| {
                        m.sent_at < message.sent_at && m.system.is_none() && !m.text.is_empty()
                    })
                });
            let quoting = before.map_or(("someone", "an older message", "none"), |m| {
                (
                    self.users[m.author].username.as_str(),
                    m.text.as_str(),
                    m.id.as_str(),
                )
            });
            let attachment = crate::files::attachment(&message.id, quoting);
            // As the real server does, a quote's link starts the text too.
            if let Some(link) = attachment.get("message_link").and_then(Value::as_str) {
                json["msg"] = json!(format!("[ ]({link}) {}", message.text));
            }
            json["attachments"] = json!(vec![attachment; message.attachments]);
        }
        // A reply or a forward: its text starts with a link to the message it
        // quotes (in this room or another), which the real server turns into
        // a quote attachment.
        if let Some(quoted) = quoted_id(&message.text).and_then(|id| {
            self.rooms
                .iter()
                .flat_map(|room| &room.messages)
                .find(|m| m.id == id)
        }) {
            let link = message.text[4..].split(')').next().unwrap_or_default();
            let quote = json!({
                "author_name": self.users[quoted.author].username,
                "text": quoted.text,
                "message_link": link,
            });
            match json["attachments"].as_array_mut() {
                Some(attachments) => attachments.insert(0, quote),
                None => json["attachments"] = json!([quote]),
            }
        }
        json
    }

    pub fn subscription_json(&self, room: &Room, dates: Dates) -> Option<Value> {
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
            "ts": dates.of(room.messages.first().map_or_else(Timestamp::now, |m| m.sent_at)),
            "_updatedAt": dates.of(Timestamp::now()),
        });
        if let Some(last_seen) = membership.last_seen {
            json["ls"] = dates.of(last_seen);
        }
        Some(json)
    }

    pub fn room_json(&self, room: &Room, dates: Dates) -> Value {
        let mut json = json!({
            "_id": room.id,
            "t": room.kind.code(),
            "msgs": room.messages.len(),
            "_updatedAt": dates.of(Timestamp::now()),
        });
        if room.kind == Kind::Direct {
            json["usernames"] = json!([self.me().username, room.name]);
            let other = self.users.iter().find(|user| user.username == room.name);
            json["uids"] = json!([self.me().id, other.map_or("", |user| &user.id)]);
        } else {
            json["name"] = json!(room.name);
        }
        // A deleted message still counts, as on the real server.
        if let Some(last) = room.messages.last() {
            json["lm"] = dates.of(last.sent_at);
        }
        json
    }
}

/// How times are written: REST and realtime differ.
#[derive(Clone, Copy)]
pub enum Dates {
    /// REST: `"2026-12-08T21:06:30.400Z"`.
    Iso,
    /// Realtime (Meteor's EJSON): `{"$date": 1796763990400}`.
    Ejson,
}

impl Dates {
    pub fn of(self, timestamp: Timestamp) -> Value {
        match self {
            Dates::Iso => json!(iso(timestamp)),
            Dates::Ejson => json!({ "$date": timestamp.as_millisecond() }),
        }
    }
}

/// How the real server writes times over REST: always three decimals.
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
/// Public channels the user isn't in: found in the directory, readable
/// before joining.
const OUTSIDE_CHANNELS: &[(&str, &str)] = &[
    ("engineering", "Builds, reviews and outages"),
    ("photography", "Share what you shot"),
    ("running-club", "Saturday mornings, all paces"),
    ("kitchen-talk", ""),
];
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
    ":partyparrot: :shipit:",
    "Released! :rockchat: Thanks @everyone, and see #announcements for the notes.",
    "Use ~the old flag~ `--fast` instead, it's _much_ quicker.",
    "```rust\nfn main() {\n    println!(\"hello\");\n}\n```",
    "```py\ndef retry(times=3):\n    \"\"\"Try again, a few times.\"\"\"\n    for n in range(times):  # from 0\n        if attempt(n):\n            return True\n    return False\n```",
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
        uploads: HashMap::new(),
        sign_ups: Vec::new(),
        profile: Profile {
            email: "tester@example.com".into(),
            bio: String::new(),
            nickname: String::new(),
            avatar: None,
            avatar_changes: 0,
            app_2fa: two_factor(),
            email_2fa: false,
            backup_codes: Vec::new(),
            access_tokens: Vec::new(),
            exports: [None, None],
        },
        tokens: HashSet::new(),
        changes: broadcast::channel(256).0,
        next_id: 0,
        // A different seed from the one making the world, for `say`.
        dice: Dice(0xC0FF_EE00_BEEF_4321),
    };

    // Users: us, then 40 others.
    let id = world.new_id();
    world.users.push(User {
        id,
        username: USERNAME.to_owned(),
        name: "Test User".to_owned(),
        status: "online",
    });
    for i in 0..40 {
        let first = FIRST_NAMES[i % FIRST_NAMES.len()];
        let last = *dice.pick(LAST_NAMES);
        let id = world.new_id();
        world.users.push(User {
            id,
            username: format!("{}.{}", first.to_lowercase(), i),
            name: format!("{first} {last}"),
            // A mix, without the dice: rolling them here would change the
            // rest of the world.
            status: match i % 6 {
                0 | 1 => "online",
                2 => "away",
                3 => "busy",
                _ => "offline",
            },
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
    // Last, so the dice roll the same for the rooms above as before.
    for &(name, _) in OUTSIDE_CHANNELS {
        rooms.push((Kind::Channel, name.to_owned(), None));
    }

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
                also_in_room: false,
                attachments: 0,
                upload: None,
                updated_at: sent_at,
                reactions: Vec::new(),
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
                    // A reply to a message that isn't itself one.
                    let parents: Vec<&Message> =
                        messages.iter().filter(|m| m.thread_id.is_none()).collect();
                    if !parents.is_empty() {
                        let parent = parents[dice.below(parents.len())];
                        message.thread_id = Some(parent.id.clone());
                        message.also_in_room = dice.chance(25);
                    }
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
        let membership = Membership {
            open: !dice.chance(8),
            favorite: dice.chance(5),
            last_seen,
        };
        if !OUTSIDE_CHANNELS.iter().any(|(outside, _)| *outside == name) {
            world.memberships.insert(id.clone(), membership);
        }
        world.rooms.push(Room {
            id,
            kind,
            name,
            fname,
            messages,
        });
    }
    add_reactions(&mut world);
    react_with_everything(&mut world);
    demo_conversation(&mut world);
    world.tokens.insert(PAT.to_owned());
    world
}

/// The person whose DM is the demo's: her username starts with this (the
/// number after it comes from her place in the list). Her picture is
/// `demo-pfp.webp` (see `rest::avatar`).
pub const DEMO_PERSON: &str = "eun-ji.";

/// The demo's conversation, in Eun-ji's DM. Yesterday ends with your build
/// working; today you share the changelog (a link with a preview) and ask
/// her about Cow strings, which she explains with a code block. The last
/// one is just now, so the DM is on top of the list, and read. Her older,
/// made-up messages stay above it all.
fn demo_conversation(world: &mut World) {
    let Some(her) = world
        .users
        .iter()
        .position(|user| user.username.starts_with(DEMO_PERSON))
    else {
        return;
    };
    // Online, for the green @.
    world.users[her].status = "online";
    let room_id = dm_id(&world.users[0].id, &world.users[her].id);
    let now = Timestamp::now();
    // Midnight here, for "yesterday" as the app shows it.
    let midnight = now
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .start_of_day()
        .map(|day| day.timestamp())
        .unwrap_or(now - SignedDuration::from_hours(12));
    let yesterday_evening = midnight - SignedDuration::from_mins(5 * 60 + 18);
    // Earlier today, but never before midnight however early it is now.
    let today = |ago: i64| {
        (now - SignedDuration::from_mins(ago)).max(midnight + SignedDuration::from_mins(1))
    };
    // The morning, for "after lunch"; if it isn't morning yet, earlier.
    let morning = (midnight + SignedDuration::from_mins(10 * 60 + 5))
        .min(today(30))
        .max(midnight + SignedDuration::from_mins(1));
    let changelog = format!(
        "Check out the latest changelog {}/releases",
        crate::markup::REPOSITORY
    );
    // When, who, what, and who reacted with what.
    type Line<'a> = (Timestamp, usize, &'a str, Vec<(&'a str, usize)>);
    let script: Vec<Line> = vec![
        (yesterday_evening, 0, "It compiled!", vec![(":fire:", her)]),
        (morning, 0, &changelog, vec![]),
        (
            morning + SignedDuration::from_mins(4),
            her,
            "I'll take a look after lunch.",
            vec![],
        ),
        (
            today(12),
            0,
            "I still don't know when to use Cow strings.",
            vec![],
        ),
        (
            today(12) + SignedDuration::from_secs(40),
            her,
            "I mostly use them when storing names of cows.",
            vec![(":joy:", 0)],
        ),
        (
            today(12) + SignedDuration::from_secs(135),
            her,
            "But seriously: when you only _sometimes_ need a new `String`.\n\
             ```rs\n\
             let text = String::from_utf8_lossy(&bytes);\n\
             match text {\n\
             \x20   // Valid UTF-8: borrowed from `bytes`, nothing copied.\n\
             \x20   Cow::Borrowed(_) => {}\n\
             \x20   // Not: a new String, with � for the bad bytes.\n\
             \x20   Cow::Owned(_) => {}\n\
             }\n\
             ```",
            vec![],
        ),
        (
            today(12) + SignedDuration::from_secs(195),
            0,
            "Aah, I see.",
            vec![],
        ),
    ];
    let mut messages = Vec::new();
    for (at, author, text, reactions) in script {
        messages.push(Message {
            id: world.new_id(),
            room_id: room_id.clone(),
            author,
            text: text.to_owned(),
            sent_at: at,
            edited_at: None,
            system: None,
            thread_id: None,
            also_in_room: false,
            attachments: 0,
            upload: None,
            updated_at: at,
            reactions: reactions
                .into_iter()
                .map(|(emoji, who)| (emoji.to_owned(), vec![who]))
                .collect(),
        });
    }
    let last = messages.last().map_or(now, |m| m.sent_at);
    let Some(room) = world.rooms.iter_mut().find(|room| room.id == room_id) else {
        return;
    };
    // The made-up ones from yesterday evening on make way.
    room.messages.retain(|m| m.sent_at < yesterday_evening);
    room.messages.extend(messages);
    if let Some(membership) = world.memberships.get_mut(&room_id) {
        membership.open = true;
        membership.last_seen = Some(last + SignedDuration::from_secs(5));
    }
}

/// Emoji people react with here, most liked first.
const REACTIONS: &[&str] = &[
    ":thumbsup:",
    ":thumbsup:",
    ":heart:",
    ":joy:",
    ":tada:",
    ":eyes:",
    ":pray:",
    ":fire:",
    ":100:",
    ":rocket:",
    ":open_mouth:",
    ":white_check_mark:",
    ":partyparrot:",
];

/// Reactions on some of the messages, from people who talk in the room,
/// you among them now and then. Its own dice, after everything else, so the
/// rooms and messages come out as they did before reactions existed.
fn add_reactions(world: &mut World) {
    let mut dice = Dice(0x00C0_FFEE_D00D_5EED);
    for room in &mut world.rooms {
        let speakers: Vec<usize> = {
            let mut seen: Vec<usize> = room.messages.iter().map(|m| m.author).collect();
            seen.sort_unstable();
            seen.dedup();
            seen
        };
        for message in &mut room.messages {
            if message.system.is_some() || !dice.chance(12) {
                continue;
            }
            for _ in 0..1 + dice.below(3) {
                let emoji = dice.pick(REACTIONS).to_string();
                let mut who: Vec<usize> = (0..1 + dice.below(4))
                    .map(|_| *dice.pick(&speakers))
                    .collect();
                if dice.chance(20) {
                    who.push(0);
                }
                who.sort_unstable();
                who.dedup();
                match message.reactions.iter_mut().find(|(e, _)| *e == emoji) {
                    Some((_, already)) => {
                        already.extend(who);
                        already.sort_unstable();
                        already.dedup();
                    }
                    None => message.reactions.push((emoji, who)),
                }
            }
        }
    }
}

/// The newest message in #random gets every emoji there is, the custom ones
/// too, from someone each: the server sets no limit, so the app must cope.
fn react_with_everything(world: &mut World) {
    let people = world.users.len();
    let Some(message) = world
        .rooms
        .iter_mut()
        .find(|room| room.name == "random")
        .and_then(|room| room.messages.iter_mut().rev().find(|m| m.system.is_none()))
    else {
        return;
    };
    let names = crate::emoji_names::standard();
    let standard = emojis::iter()
        .filter(|emoji| emoji.unicode_version() <= crate::emoji_names::NEWEST)
        .map(|emoji| names.name(emoji));
    let custom = crate::markup::CUSTOM_EMOJI
        .iter()
        .map(|(name, _, _)| (*name).to_owned());
    message.reactions = custom
        .chain(standard)
        .enumerate()
        .map(|(index, name)| {
            // You're among a few, so some show as yours; a few have many.
            let mut who = vec![1 + index % (people - 1).max(1)];
            if index % 7 == 0 {
                who.push(0);
            }
            if index % 50 == 0 {
                who.extend(1..people.min(12));
            }
            who.sort_unstable();
            who.dedup();
            (format!(":{name}:"), who)
        })
        .collect();
}

/// Whether the real server would take `name` (no colons) as an emoji: a
/// JoyPixels short name, or one of the custom emoji or their aliases. Looser
/// than the server: any name the app reads (`emoji_names`) passes, GitHub's
/// and Unicode's too.
pub fn emoji_exists(name: &str) -> bool {
    crate::emoji_names::standard().emoji(name).is_some()
        || crate::markup::CUSTOM_EMOJI
            .iter()
            .any(|(custom, aliases, _)| *custom == name || aliases.contains(&name))
}

impl World {
    /// Adds (`on`) or takes back the logged-in user's reaction with `emoji`
    /// (a short name, colons optional) to a message, telling the websocket.
    pub fn react(&mut self, message_id: &str, emoji: &str, on: bool) -> Result<(), &'static str> {
        let name = emoji.trim_matches(':');
        if !emoji_exists(name) {
            return Err("Invalid emoji provided.");
        }
        let emoji = format!(":{name}:");
        let (room_id, index) = self
            .rooms
            .iter()
            .find_map(|room| {
                let index = room.messages.iter().position(|m| m.id == message_id)?;
                Some((room.id.clone(), index))
            })
            .ok_or("The required \"messageId\" param is invalid.")?;
        let message = &mut self.room_mut(&room_id).unwrap().messages[index];
        let at = message.reactions.iter().position(|(e, _)| *e == emoji);
        let mine = at.is_some_and(|at| message.reactions[at].1.contains(&0));
        if mine == on {
            return Ok(());
        }
        match (at, on) {
            (Some(at), true) => message.reactions[at].1.push(0),
            (None, true) => message.reactions.push((emoji, vec![0])),
            (Some(at), false) => {
                message.reactions[at].1.retain(|&u| u != 0);
                if message.reactions[at].1.is_empty() {
                    message.reactions.remove(at);
                }
            }
            (None, false) => {}
        }
        message.updated_at = Timestamp::now();
        self.message_changed(&room_id, index);
        Ok(())
    }
}

/// Where login tokens are kept between runs: the system's temporary folder.
fn tokens_file() -> std::path::PathBuf {
    std::env::temp_dir().join("rockchat-dummy-tokens.txt")
}

impl World {
    /// Takes back the login tokens saved by earlier runs, if any.
    pub fn load_tokens(&mut self) {
        if let Ok(saved) = std::fs::read_to_string(tokens_file()) {
            self.tokens.extend(saved.lines().map(str::to_owned));
        }
    }

    pub fn token_works(&self, token: &str) -> bool {
        self.tokens.contains(token)
    }

    /// A new login token, working from now on.
    pub fn issue_token(&mut self) -> String {
        // The time keeps it from matching a token saved by an earlier run:
        // `new_id` starts the same way every run.
        let token = format!(
            "token-{}-{}",
            jiff::Timestamp::now().as_millisecond(),
            self.new_id()
        );
        self.tokens.insert(token.clone());
        self.save_tokens();
        token
    }

    /// Logging out: `token` stops working. The probe's PAT survives, so it
    /// can be used again.
    pub fn forget_token(&mut self, token: &str) {
        if token != PAT {
            self.tokens.remove(token);
            self.save_tokens();
        }
    }

    /// Every login token stops working; the PAT survives.
    pub fn revoke_tokens(&mut self) {
        self.tokens.retain(|token| token == PAT);
        self.save_tokens();
    }

    fn save_tokens(&self) {
        // The PAT is built in, no need to save it.
        let lines: Vec<&str> = self
            .tokens
            .iter()
            .map(String::as_str)
            .filter(|&token| token != PAT)
            .collect();
        if let Err(error) = std::fs::write(tokens_file(), lines.join("\n")) {
            println!(
                "couldn't save login tokens to {}: {error}",
                tokens_file().display()
            );
        }
    }
}

/// The ID of the message a reply quotes, from the link starting its text:
/// `[ ](https://server/channel/name?msg=ID) ...`.
fn quoted_id(text: &str) -> Option<&str> {
    let link = text.strip_prefix("[ ](")?.split(')').next()?;
    let id = link.split("msg=").nth(1)?;
    Some(id.split('&').next().unwrap_or(id))
}

/// How `chat.search` reads its `searchText`, as the real server does (see
/// the probe): a regular expression between slashes, with its flags
/// (`/deploy(ed)?/i`), matching anywhere; otherwise whole words, any of
/// them, case ignored. (The real server also matches other forms of a word,
/// "deployed" for "deploy", and takes filters like `from:me`; this doesn't.)
pub enum Search {
    Regex(fancy_regex::Regex),
    Words(Vec<String>),
}

impl Search {
    pub fn new(text: &str) -> Search {
        // Cut at every slash, as the real server does: `/a\/b/i` is the
        // pattern `a\` with flags `b` (and finds nothing).
        let parts: Vec<&str> = text.split('/').collect();
        if parts.len() >= 3 && parts[0].is_empty() {
            let (pattern, flags) = (parts[1], parts[2]);
            let regex = flags
                .chars()
                .all(|c| "imxs".contains(c))
                .then(|| {
                    let flags = if flags.is_empty() {
                        String::new()
                    } else {
                        format!("(?{flags})")
                    };
                    fancy_regex::Regex::new(&format!("{flags}{pattern}")).ok()
                })
                .flatten()
                // A bad one finds nothing, as a pattern nothing matches.
                .unwrap_or_else(|| fancy_regex::Regex::new("[^\\s\\S]").unwrap());
            return Search::Regex(regex);
        }
        // Filters like `from:me` aren't supported here: left out.
        let plain: Vec<&str> = text
            .split_whitespace()
            .filter(|token| !token.contains(':'))
            .collect();
        Search::Words(words(&plain.join(" ")))
    }

    pub fn matches(&self, text: &str) -> bool {
        match self {
            Search::Regex(regex) => regex.is_match(text).unwrap_or(false),
            Search::Words(wanted) => {
                let have = words(text);
                wanted.iter().any(|word| have.contains(word))
            }
        }
    }
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_reads_regexes_and_words() {
        let regex = Search::new("/depl.y/i");
        assert!(regex.matches("Redeploy it"));
        assert!(!Search::new("/DEPLOY/").matches("deploy"));
        let words = Search::new("deploy");
        assert!(words.matches("The Deploy went fine"));
        assert!(!words.matches("redeploy"));
        assert!(!Search::new("depl").matches("deploy"));
        // Cut at the slash, as the real server: nothing found.
        assert!(!Search::new(r"/a\/b/i").matches("a/b"));
        assert!(Search::new(r"/a\x2Fb/i").matches("A/B"));
    }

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
        // Channels, groups, DMs, note-to-self, and channels we're not in.
        assert_eq!(world.rooms.len(), 3 + 6 + 40 + 1 + OUTSIDE_CHANNELS.len());
        assert_eq!(world.memberships.len(), 3 + 6 + 40 + 1);
        assert_eq!(world.me().id.len(), 17);
        // Note-to-self: our ID twice.
        let me = &world.me().id;
        assert!(world.room(&format!("{me}{me}")).is_some());
    }
}
