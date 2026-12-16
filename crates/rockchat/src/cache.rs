//! What the app keeps on disk between runs, so it starts and opens rooms
//! without waiting for the network: the room list, each room's messages,
//! people's pictures, and your account (for the My account window). Never who's online: that's stale in seconds.
//!
//! One SQLite file per server and user, in the OS's cache folder, encrypted
//! with SQLCipher. The key is the login's token, hashed to the key's size;
//! the token is kept with the saved session (see `saved_session`): no
//! secret of its own to keep. The token is already a
//! long random secret, so SQLCipher's key stretching (meant for passwords
//! people choose) would only slow down every launch; it's skipped. A new token (a new login) can't read the old file,
//! which is then started afresh. Logging out deletes the file.
//!
//! A room's stored messages are always one unbroken stretch: from the newest
//! back to wherever someone scrolled. That's what lets a stored room be
//! brought up to date with one `chat.syncMessages` call. So messages from
//! before the stretch are never stored, only those inside or after it.
//!
//! It's only a cache: anything going wrong (no key, an unreadable file, a
//! full disk) is printed and the app carries on as if nothing were stored.
//! The calls are quick enough (a millisecond or so) to make on the main
//! thread, except opening, which is on the disk and sets the file up if
//! it's new.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use rocketchat_api::markup::CustomEmoji;
use rocketchat_api::message::Message;
use rocketchat_api::server::AccountOptions;
use rocketchat_api::user::Profile;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::room_list::RoomEntry;

/// Bump when what's stored changes shape: an older file is then emptied.
const SCHEMA_VERSION: i32 = 6;

const SCHEMA: &str = "
    CREATE TABLE stored (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE messages (
        id TEXT PRIMARY KEY,
        room_id TEXT NOT NULL,
        sent_at INTEGER NOT NULL,
        json TEXT NOT NULL
    );
    CREATE INDEX messages_by_room ON messages (room_id, sent_at);
    CREATE TABLE rooms (
        room_id TEXT PRIMARY KEY,
        synced_at INTEGER,
        at_start INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE avatars (
        username TEXT PRIMARY KEY,
        content_type TEXT NOT NULL,
        bytes BLOB NOT NULL,
        fetched_at INTEGER NOT NULL
    );
    CREATE TABLE emoji (
        name TEXT PRIMARY KEY,
        still_format TEXT NOT NULL,
        still BLOB NOT NULL,
        animated BLOB
    );
    CREATE TABLE pictures (
        url TEXT PRIMARY KEY,
        content_type TEXT NOT NULL,
        bytes BLOB NOT NULL,
        width INTEGER NOT NULL,
        height INTEGER NOT NULL
    );
";

/// The cache, shared (`Rc`) by everything that reads or writes it. Starts
/// closed; [`Cache::set`] opens it once [`open`] is done in the background.
#[derive(Default)]
pub struct Cache(RefCell<Option<Opened>>);

/// An open cache file, ready to hand to [`Cache::set`].
pub struct Opened {
    connection: Connection,
    path: PathBuf,
}

/// A custom emoji's picture, shrunk to emoji size: a still one (`png`, or
/// `svg` as sent) and, if it moves, an animated GIF.
#[derive(Clone)]
pub struct StoredEmoji {
    pub still_format: String,
    pub still: Vec<u8>,
    pub animated: Option<Vec<u8>>,
}

/// What's known about a room's stored stretch of messages.
#[derive(Default)]
pub struct StoredRoom {
    /// The newest update the stored messages are up to date with; where the
    /// next sync picks up. `None` if nothing is stored.
    pub synced_at: Option<Timestamp>,
    /// The stretch reaches back to the room's first message.
    pub at_start: bool,
}

/// A stored picture.
/// An attachment's picture as its bubble shows it (already shrunk).
pub struct StoredPicture {
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

pub struct StoredAvatar {
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub fetched_at: Timestamp,
}

/// Opens (or makes) the cache for a user on a server, locked with their
/// login token. On the disk: call off the main thread.
pub fn open(server: &str, user_id: &str, auth_token: &str) -> Result<Opened, String> {
    let folder = crate::paths::cache_dir().ok_or("no cache folder")?;
    std::fs::create_dir_all(&folder).map_err(|e| format!("can't make {folder:?}: {e}"))?;
    // A name that doesn't spell out the server or the user.
    let path = folder.join(format!("{:016x}.db", fnv1a(&format!("{server}|{user_id}"))));
    let key = key_for(auth_token);

    let started = std::time::Instant::now();
    let connection = match connect(&path, &key) {
        Ok(connection) => connection,
        // Locked with another token (an earlier login), or damaged: it's
        // only a cache, start again.
        Err(error) => {
            log::warn!("the cache was unreadable ({error}); starting a new one");
            remove_files(&path);
            connect(&path, &key).map_err(|e| format!("can't open the cache: {e}"))?
        }
    };
    log::debug!("cache: opened {path:?} in {:?}", started.elapsed());
    Ok(Opened { connection, path })
}

/// The cache's key for a login token: its SHA-256, as the 64 hex digits
/// SQLCipher takes as a key itself, with no stretching.
fn key_for(auth_token: &str) -> String {
    Sha256::digest(auth_token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Opens the file at `path` with `key`, 64 hex digits (see [`key_for`]).
fn connect(path: &Path, key: &str) -> rusqlite::Result<Connection> {
    let connection = Connection::open(path)?;
    // SQLite can't take a parameter here; hex digits need no quoting.
    debug_assert!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()));
    connection.execute_batch(&format!("PRAGMA key = \"x'{key}'\";"))?;
    // Fails here if the key is wrong: everything is encrypted, even this.
    let version: i32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    // Any other layout (or a new file) starts afresh: the cache is only a
    // copy of what the server has, so nothing is lost.
    if version != SCHEMA_VERSION {
        log::debug!("cache: new file (or layout {version}, not {SCHEMA_VERSION}), setting it up");
        connection.execute_batch(
            "DROP TABLE IF EXISTS stored; DROP TABLE IF EXISTS messages;
             DROP TABLE IF EXISTS rooms; DROP TABLE IF EXISTS avatars;
             DROP TABLE IF EXISTS pictures; DROP TABLE IF EXISTS emoji;",
        )?;
        connection.execute_batch(SCHEMA)?;
        connection.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    // Faster writes; the price is two extra files next to it.
    connection.execute_batch("PRAGMA journal_mode = WAL;")?;
    Ok(connection)
}

fn remove_files(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        _ = std::fs::remove_file(file);
    }
}

/// A stable hash (Rust's own may change between versions), for file names.
/// The folder of opened attachments that goes with a cache file.
fn files_dir(path: &Path) -> PathBuf {
    path.with_extension("files")
}

pub(crate) fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn millis(timestamp: Timestamp) -> i64 {
    timestamp.as_millisecond()
}

fn from_millis(millis: i64) -> Option<Timestamp> {
    Timestamp::from_millisecond(millis).ok()
}

impl Cache {
    /// Opens the cache with what [`open`] made.
    pub fn set(&self, opened: Opened) {
        *self.0.borrow_mut() = Some(opened);
    }

    /// Whether [`Cache::set`] has opened it.
    pub fn is_open(&self) -> bool {
        self.0.borrow().is_some()
    }

    /// Where opened attachments are saved: a folder next to the file,
    /// deleted with it. `None` while closed.
    pub fn files_dir(&self) -> Option<PathBuf> {
        self.0
            .borrow()
            .as_ref()
            .map(|opened| files_dir(&opened.path))
    }

    /// Runs `f` on the open file. Closed, or `f` failed: prints why and
    /// gives the default (nothing stored).
    fn with<T: Default>(
        &self,
        what: &str,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> T {
        let opened = self.0.borrow();
        let Some(opened) = opened.as_ref() else {
            return T::default();
        };
        f(&opened.connection).unwrap_or_else(|error| {
            log::warn!("cache: couldn't {what}: {error}");
            T::default()
        })
    }

    /// Closes the cache, to be deleted: for logging out. Delete it off the
    /// main thread with what this returns.
    pub fn take_for_deletion(&self) -> Option<Deletion> {
        let opened = self.0.borrow_mut().take()?;
        Some(Deletion { path: opened.path })
    }

    // The room list.

    pub fn room_list(&self) -> Option<Vec<RoomEntry>> {
        let json: Option<String> = self.with("read the room list", |db| {
            db.query_row(
                "SELECT value FROM stored WHERE key = 'room_list'",
                [],
                |row| row.get(0),
            )
            .optional()
        });
        let rooms: Option<Vec<RoomEntry>> = serde_json::from_str(&json?).ok();
        log::debug!(
            "cache: read the room list, {} rooms",
            rooms.as_ref().map_or(0, Vec::len)
        );
        rooms
    }

    pub fn save_room_list(&self, rooms: &[RoomEntry]) {
        let Ok(json) = serde_json::to_string(rooms) else {
            return;
        };
        log::debug!("cache: saving the room list, {} rooms", rooms.len());
        self.with("save the room list", |db| {
            db.execute(
                "INSERT OR REPLACE INTO stored (key, value) VALUES ('room_list', ?1)",
                [json],
            )
            .map(drop)
        });
    }

    /// The room open when the app was last used.
    pub fn last_room(&self) -> Option<String> {
        self.with("read the last room", |db| {
            db.query_row(
                "SELECT value FROM stored WHERE key = 'last_room'",
                [],
                |row| row.get(0),
            )
            .optional()
        })
    }

    pub fn save_last_room(&self, room_id: &str) {
        self.with("save the last room", |db| {
            db.execute(
                "INSERT OR REPLACE INTO stored (key, value) VALUES ('last_room', ?1)",
                [room_id],
            )
            .map(drop)
        });
    }

    /// The server's name, as last fetched.
    pub fn site_name(&self) -> Option<String> {
        self.with("read the server's name", |db| {
            db.query_row(
                "SELECT value FROM stored WHERE key = 'site_name'",
                [],
                |row| row.get(0),
            )
            .optional()
        })
    }

    pub fn save_site_name(&self, name: &str) {
        self.with("save the server's name", |db| {
            db.execute(
                "INSERT OR REPLACE INTO stored (key, value) VALUES ('site_name', ?1)",
                [name],
            )
            .map(drop)
        });
    }

    /// Your account and what the server lets you change about it, as last
    /// fetched: for the My account window to show until the fresh ones come.
    pub fn account(&self) -> Option<(Profile, AccountOptions)> {
        let json: Option<String> = self.with("read your account", |db| {
            db.query_row(
                "SELECT value FROM stored WHERE key = 'account'",
                [],
                |row| row.get(0),
            )
            .optional()
        });
        serde_json::from_str(&json?).ok()
    }

    pub fn save_account(&self, profile: &Profile, options: &AccountOptions) {
        let Ok(json) = serde_json::to_string(&(profile, options)) else {
            return;
        };
        log::debug!("cache: saving your account");
        self.with("save your account", |db| {
            db.execute(
                "INSERT OR REPLACE INTO stored (key, value) VALUES ('account', ?1)",
                [json],
            )
            .map(drop)
        });
    }

    /// The size of the whole picture at `url` (an original behind a server
    /// thumbnail), once the viewer has had it: messages only give the
    /// thumbnail's, and the viewer opens at the right size with this.
    pub fn original_size(&self, url: &str) -> Option<(u32, u32)> {
        let value: Option<String> = self.with("read a picture's size", |db| {
            db.query_row(
                "SELECT value FROM stored WHERE key = ?1",
                [format!("size:{url}")],
                |row| row.get(0),
            )
            .optional()
        });
        let value = value?;
        let (width, height) = value.split_once('x')?;
        Some((width.parse().ok()?, height.parse().ok()?))
    }

    pub fn save_original_size(&self, url: &str, (width, height): (u32, u32)) {
        self.with("save a picture's size", |db| {
            db.execute(
                "INSERT OR REPLACE INTO stored (key, value) VALUES (?1, ?2)",
                [format!("size:{url}"), format!("{width}x{height}")],
            )
            .map(drop)
        });
    }

    /// The server's custom emoji, as last fetched.
    pub fn custom_emoji(&self) -> Option<Vec<CustomEmoji>> {
        let json: Option<String> = self.with("read the custom emoji", |db| {
            db.query_row(
                "SELECT value FROM stored WHERE key = 'custom_emoji'",
                [],
                |row| row.get(0),
            )
            .optional()
        });
        serde_json::from_str(&json?).ok()
    }

    pub fn save_custom_emoji(&self, emoji: &[CustomEmoji]) {
        let Ok(json) = serde_json::to_string(emoji) else {
            return;
        };
        self.with("save the custom emoji", |db| {
            db.execute(
                "INSERT OR REPLACE INTO stored (key, value) VALUES ('custom_emoji', ?1)",
                [json],
            )
            .map(drop)
        });
    }

    /// A custom emoji's picture, shrunk: see [`StoredEmoji`].
    pub fn emoji_picture(&self, name: &str) -> Option<StoredEmoji> {
        self.with("read an emoji", |db| {
            db.query_row(
                "SELECT still_format, still, animated FROM emoji WHERE name = ?1",
                [name],
                |row| {
                    Ok(StoredEmoji {
                        still_format: row.get(0)?,
                        still: row.get(1)?,
                        animated: row.get(2)?,
                    })
                },
            )
            .optional()
        })
    }

    pub fn save_emoji_picture(&self, name: &str, emoji: &StoredEmoji) {
        self.with("save an emoji", |db| {
            db.execute(
                "INSERT OR REPLACE INTO emoji (name, still_format, still, animated)
                 VALUES (?1, ?2, ?3, ?4)",
                params![name, emoji.still_format, emoji.still, emoji.animated],
            )
            .map(drop)
        });
    }

    // Messages.

    pub fn stored_room(&self, room_id: &str) -> StoredRoom {
        self.with("read a room's state", |db| {
            db.query_row(
                "SELECT synced_at, at_start FROM rooms WHERE room_id = ?1",
                [room_id],
                |row| {
                    Ok(StoredRoom {
                        synced_at: row.get::<_, Option<i64>>(0)?.and_then(from_millis),
                        at_start: row.get(1)?,
                    })
                },
            )
            .optional()
            .map(Option::unwrap_or_default)
        })
    }

    /// Up to `count` of the newest stored messages, oldest first.
    pub fn latest(&self, room_id: &str, count: u32) -> Vec<Message> {
        self.messages(
            "SELECT json FROM messages WHERE room_id = ?1 AND sent_at <= ?2
             ORDER BY sent_at DESC LIMIT ?3",
            room_id,
            i64::MAX,
            count,
        )
    }

    /// Up to `count` stored messages sent before `before`, oldest first.
    pub fn before(&self, room_id: &str, before: Timestamp, count: u32) -> Vec<Message> {
        self.messages(
            "SELECT json FROM messages WHERE room_id = ?1 AND sent_at < ?2
             ORDER BY sent_at DESC LIMIT ?3",
            room_id,
            millis(before),
            count,
        )
    }

    fn messages(&self, sql: &str, room_id: &str, at: i64, count: u32) -> Vec<Message> {
        let mut messages: Vec<Message> = self.with("read messages", |db| {
            let mut statement = db.prepare_cached(sql)?;
            let rows =
                statement.query_map(params![room_id, at, count], |row| row.get::<_, String>(0))?;
            // A row this version can't read is skipped, not fatal.
            Ok(rows
                .filter_map(|json| serde_json::from_str(&json.ok()?).ok())
                .collect())
        });
        messages.reverse();
        messages
    }

    /// Stores a room's latest page, fetched afresh, in place of whatever was
    /// stored: from now on the stretch starts there.
    pub fn replace_room(&self, room_id: &str, latest: &[Message]) {
        let synced_at = latest.iter().filter_map(|m| m.updated_at).max();
        log::debug!(
            "cache: room {room_id}: storing the latest {} messages afresh",
            latest.len()
        );
        self.with("store a room", |db| {
            let transaction = db.unchecked_transaction()?;
            transaction.execute("DELETE FROM messages WHERE room_id = ?1", [room_id])?;
            for message in latest {
                put(&transaction, message)?;
            }
            transaction.execute(
                "INSERT OR REPLACE INTO rooms (room_id, synced_at, at_start) VALUES (?1, ?2, 0)",
                params![room_id, synced_at.map(millis)],
            )?;
            transaction.commit()
        });
    }

    /// Stores a page from just before the stretch, extending it back. An
    /// empty page means the stretch now reaches the room's start. A room
    /// with nothing stored is left alone: a stretch starts at the newest.
    pub fn add_older(&self, room_id: &str, page: &[Message]) {
        self.with("store older messages", |db| {
            let stored: Option<i64> = db
                .query_row("SELECT 1 FROM rooms WHERE room_id = ?1", [room_id], |row| {
                    row.get(0)
                })
                .optional()?;
            if stored.is_none() {
                log::debug!("cache: room {room_id}: not stored, so older messages aren't");
                return Ok(());
            }
            match page.len() {
                0 => log::debug!("cache: room {room_id}: reached its start"),
                n => log::debug!("cache: room {room_id}: storing {n} older messages"),
            }
            let transaction = db.unchecked_transaction()?;
            for message in page {
                put(&transaction, message)?;
            }
            if page.is_empty() {
                transaction.execute(
                    "UPDATE rooms SET at_start = 1 WHERE room_id = ?1",
                    [room_id],
                )?;
            }
            transaction.commit()
        });
    }

    /// Takes in messages that arrived or changed (live, or from a sync):
    /// each replaces our copy, or joins the stretch if it falls inside it or
    /// after it. Those from before the stretch are dropped: storing them
    /// would leave a gap. Nothing stored for the room: nothing to extend.
    pub fn merge(&self, room_id: &str, messages: &[Message]) {
        if messages.is_empty() {
            return;
        }
        self.with("store new messages", |db| {
            let oldest: Option<i64> = db.query_row(
                "SELECT MIN(sent_at) FROM messages WHERE room_id = ?1",
                [room_id],
                |row| row.get(0),
            )?;
            let Some(oldest) = oldest else {
                log::debug!(
                    "cache: room {room_id}: not stored, {} new messages not kept",
                    messages.len()
                );
                return Ok(());
            };
            let transaction = db.unchecked_transaction()?;
            let mut kept = 0;
            for message in messages {
                if millis(message.sent_at) >= oldest {
                    put(&transaction, message)?;
                    kept += 1;
                }
            }
            log::debug!(
                "cache: room {room_id}: stored {kept} new or changed messages, \
                 dropped {} from before the stretch",
                messages.len() - kept
            );
            transaction.commit()
        });
    }

    /// Notes that the stored room is up to date with changes until `at`.
    pub fn synced(&self, room_id: &str, at: Timestamp) {
        log::debug!("cache: room {room_id}: up to date until {at}");
        self.with("note a sync", |db| {
            db.execute(
                "UPDATE rooms SET synced_at = MAX(COALESCE(synced_at, 0), ?2) WHERE room_id = ?1",
                params![room_id, millis(at)],
            )
            .map(drop)
        });
    }

    pub fn remove_message(&self, message_id: &str) {
        self.with("remove a message", |db| {
            db.execute("DELETE FROM messages WHERE id = ?1", [message_id])
                .map(drop)
        });
    }

    /// Forgets a room's messages, e.g. when a sync can't be trusted.
    pub fn forget_room(&self, room_id: &str) {
        log::debug!("cache: room {room_id}: forgotten");
        self.with("forget a room", |db| {
            db.execute("DELETE FROM messages WHERE room_id = ?1", [room_id])?;
            db.execute("DELETE FROM rooms WHERE room_id = ?1", [room_id])
                .map(drop)
        });
    }

    // Pictures.

    pub fn avatar(&self, username: &str) -> Option<StoredAvatar> {
        self.with("read a picture", |db| {
            db.query_row(
                "SELECT content_type, bytes, fetched_at FROM avatars WHERE username = ?1",
                [username],
                |row| {
                    let (content_type, bytes) = (row.get(0)?, row.get(1)?);
                    Ok(from_millis(row.get(2)?).map(|fetched_at| StoredAvatar {
                        content_type,
                        bytes,
                        fetched_at,
                    }))
                },
            )
            .optional()
            .map(Option::flatten)
        })
    }

    /// An attachment's picture, by its URL. Uploads never change, so a
    /// stored one is good for ever.
    pub fn picture(&self, url: &str) -> Option<StoredPicture> {
        self.with("read an attachment's picture", |db| {
            db.query_row(
                "SELECT content_type, bytes, width, height FROM pictures WHERE url = ?1",
                [url],
                |row| {
                    Ok(StoredPicture {
                        content_type: row.get(0)?,
                        bytes: row.get(1)?,
                        width: row.get(2)?,
                        height: row.get(3)?,
                    })
                },
            )
            .optional()
        })
    }

    pub fn save_picture(&self, url: &str, picture: &StoredPicture) {
        log::debug!("cache: storing a picture, {} bytes", picture.bytes.len());
        self.with("save an attachment's picture", |db| {
            db.execute(
                "INSERT OR REPLACE INTO pictures (url, content_type, bytes, width, height)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    url,
                    picture.content_type,
                    picture.bytes,
                    picture.width,
                    picture.height
                ],
            )
            .map(drop)
        });
    }

    /// Your own picture as the My account window shows it, bigger than
    /// `avatar`'s: its type and bytes, if the one stored has this `etag`
    /// (see [`Profile::avatar_etag`]).
    pub fn my_picture(&self, etag: Option<&str>) -> Option<(String, Vec<u8>)> {
        let picture = self.picture(&my_picture_key(etag))?;
        Some((picture.content_type, picture.bytes))
    }

    /// Stores it, in place of any before. With the attachments' pictures,
    /// under a name no URL has.
    pub fn save_my_picture(&self, etag: Option<&str>, content_type: &str, bytes: &[u8]) {
        self.with("forget your old picture", |db| {
            db.execute("DELETE FROM pictures WHERE url LIKE 'my-picture:%'", [])
                .map(drop)
        });
        let picture = StoredPicture {
            content_type: content_type.to_owned(),
            bytes: bytes.to_vec(),
            // Not needed: it's always drawn at one size.
            width: 0,
            height: 0,
        };
        self.save_picture(&my_picture_key(etag), &picture);
    }

    pub fn save_avatar(&self, username: &str, content_type: &str, bytes: &[u8]) {
        self.with("save a picture", |db| {
            db.execute(
                "INSERT OR REPLACE INTO avatars (username, content_type, bytes, fetched_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![username, content_type, bytes, millis(Timestamp::now())],
            )
            .map(drop)
        });
    }
}

fn my_picture_key(etag: Option<&str>) -> String {
    format!("my-picture:{}", etag.unwrap_or_default())
}

fn put(db: &Connection, message: &Message) -> rusqlite::Result<()> {
    let json = serde_json::to_string(message).unwrap_or_default();
    db.execute(
        "INSERT OR REPLACE INTO messages (id, room_id, sent_at, json) VALUES (?1, ?2, ?3, ?4)",
        params![message.id, message.room_id, millis(message.sent_at), json],
    )
    .map(drop)
}

/// A closed cache, to be deleted: see [`Cache::take_for_deletion`].
pub struct Deletion {
    path: PathBuf,
}

impl Deletion {
    /// Deletes the file. Blocks on the disk: call off the main thread.
    pub fn run(self) {
        log::debug!("cache: deleting {:?}", self.path);
        remove_files(&self.path);
        let files = files_dir(&self.path);
        if let Err(error) = std::fs::remove_dir_all(&files)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("couldn't delete {files:?}: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A cache in a temporary file, with a made-up key (no keychain).
    fn cache() -> (Cache, tempfile_path::TempPath) {
        let path = tempfile_path::TempPath::new();
        let key = "00".repeat(32);
        let connection = connect(&path.0, &key).unwrap();
        let cache = Cache::default();
        cache.set(Opened {
            connection,
            path: path.0.clone(),
        });
        (cache, path)
    }

    /// Just enough of a temporary file, without another dependency.
    mod tempfile_path {
        use std::path::PathBuf;

        pub struct TempPath(pub PathBuf);

        impl TempPath {
            pub fn new() -> Self {
                let name = format!("rockchat-test-{}-{}.db", std::process::id(), rand());
                TempPath(std::env::temp_dir().join(name))
            }
        }

        /// Different for each test running at once.
        fn rand() -> u64 {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            NEXT.fetch_add(1, Ordering::Relaxed)
        }

        impl Drop for TempPath {
            fn drop(&mut self) {
                super::remove_files(&self.0);
            }
        }
    }

    fn message(id: &str, sent: i64, updated: i64, text: &str) -> Message {
        serde_json::from_value(json!({
            "_id": id, "rid": "r", "msg": text,
            "ts": { "$date": sent }, "_updatedAt": { "$date": updated },
            "u": { "_id": "u", "username": "alice" }
        }))
        .unwrap()
    }

    fn texts(messages: &[Message]) -> Vec<&str> {
        messages.iter().map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn a_stretch_grows_and_stays_unbroken() {
        let (cache, _file) = cache();
        assert!(cache.latest("r", 10).is_empty());

        cache.replace_room("r", &[message("b", 20, 21, "b"), message("c", 30, 35, "c")]);
        assert_eq!(texts(&cache.latest("r", 10)), ["b", "c"]);
        assert_eq!(cache.stored_room("r").synced_at, from_millis(35));

        // From a sync: an edit, a new message, and one from before the stretch.
        cache.merge(
            "r",
            &[
                message("c", 30, 40, "c, edited"),
                message("d", 50, 50, "d"),
                message("old", 5, 45, "too old"),
            ],
        );
        cache.synced("r", from_millis(50).unwrap());
        assert_eq!(texts(&cache.latest("r", 10)), ["b", "c, edited", "d"]);
        assert_eq!(cache.stored_room("r").synced_at, from_millis(50));

        // Scrolling back: older pages, then the start.
        cache.add_older("r", &[message("a", 10, 10, "a")]);
        assert_eq!(
            texts(&cache.before("r", from_millis(20).unwrap(), 10)),
            ["a"]
        );
        assert!(!cache.stored_room("r").at_start);
        cache.add_older("r", &[]);
        assert!(cache.stored_room("r").at_start);

        cache.remove_message("d");
        assert_eq!(texts(&cache.latest("r", 2)), ["b", "c, edited"]);

        cache.forget_room("r");
        assert!(cache.latest("r", 10).is_empty());
        assert!(cache.stored_room("r").synced_at.is_none());
    }

    #[test]
    fn nothing_stored_means_nothing_to_extend() {
        let (cache, _file) = cache();
        cache.merge("r", &[message("x", 1, 1, "x")]);
        cache.add_older("r", &[message("y", 0, 0, "y")]);
        assert!(cache.latest("r", 10).is_empty());
    }

    #[test]
    fn wrong_key_is_noticed() {
        let path = tempfile_path::TempPath::new();
        connect(&path.0, &key_for("token-one")).unwrap();
        assert!(connect(&path.0, &key_for("token-two")).is_err());
        assert!(connect(&path.0, &key_for("token-one")).is_ok());
    }

    #[test]
    fn pictures_are_kept_by_url() {
        let (cache, _file) = cache();
        assert!(cache.picture("/file-upload/a/x.png").is_none());
        let picture = StoredPicture {
            content_type: "image/png".into(),
            bytes: vec![1, 2, 3],
            width: 320,
            height: 200,
        };
        cache.save_picture("/file-upload/a/x.png", &picture);
        let stored = cache.picture("/file-upload/a/x.png").unwrap();
        assert_eq!(
            (
                stored.content_type.as_str(),
                stored.bytes,
                stored.width,
                stored.height
            ),
            ("image/png", vec![1, 2, 3], 320, 200)
        );
        assert!(cache.picture("/file-upload/b/x.png").is_none());
    }

    #[test]
    fn your_account_and_picture_are_kept() {
        let (cache, _file) = cache();
        assert!(cache.account().is_none());
        let profile = Profile {
            id: "u1".into(),
            username: "alice".into(),
            name: Some("Alice".into()),
            email: None,
            bio: None,
            nickname: None,
            has_password: true,
            two_factor_app: false,
            two_factor_email: false,
            avatar_etag: Some("one".into()),
            roles: vec!["user".into()],
        };
        let options = AccountOptions::from_settings(&[]);
        cache.save_account(&profile, &options);
        assert_eq!(cache.account(), Some((profile, options)));

        cache.save_my_picture(Some("one"), "image/png", &[1]);
        assert_eq!(
            cache.my_picture(Some("one")),
            Some(("image/png".into(), vec![1]))
        );
        // A new one takes its place; another tag is another picture.
        cache.save_my_picture(None, "image/svg+xml", &[2]);
        assert!(cache.my_picture(Some("one")).is_none());
        assert_eq!(
            cache.my_picture(None),
            Some(("image/svg+xml".into(), vec![2]))
        );
    }

    #[test]
    fn original_sizes_are_kept_by_url() {
        let (cache, _file) = cache();
        assert_eq!(cache.original_size("/file-upload/a/x.png"), None);
        cache.save_original_size("/file-upload/a/x.png", (2443, 1924));
        assert_eq!(
            cache.original_size("/file-upload/a/x.png"),
            Some((2443, 1924))
        );
        assert_eq!(cache.original_size("/file-upload/b/x.png"), None);
    }

    #[test]
    fn closed_cache_stores_nothing() {
        let cache = Cache::default();
        cache.replace_room("r", &[message("a", 1, 1, "a")]);
        assert!(cache.latest("r", 10).is_empty());
        assert!(cache.room_list().is_none());
    }
}
