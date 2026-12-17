//! Your own names and pictures for people and group chats: shown instead of
//! the server's, on this computer only. Nobody else sees them, and the
//! server is never told.
//!
//! Kept in the server's overrides folder ([`overrides_dir`]), so they stay
//! when you log out:
//!
//! - `names.json`: people by user ID (usernames can change), group chats by
//!   room ID; each with what the server called them when you chose, so the
//!   file can be read.
//! - `pictures/person-<user ID>.png`, `pictures/room-<room ID>.png`: shrunk
//!   to avatar size when chosen.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::*;
use rocketchat_api::room::RoomKind;
use serde::{Deserialize, Serialize};

use crate::avatars::MAX_PIXELS;
use crate::room_list::RoomEntry;

/// Where your overrides for a server are kept:
/// `~/Library/Application Support/rockchat/overrides/<host>/` on macOS.
/// Not the cache: they're your own, and stay when you log out.
pub fn overrides_dir(server: &str) -> Option<PathBuf> {
    let host = server
        .split_once("://")
        .map_or(server, |(_, rest)| rest)
        .trim_end_matches('/')
        .replace(['/', ':'], "_");
    Some(crate::paths::config_dir()?.join("overrides").join(host))
}

/// Who or what an override is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Subject {
    /// A person, by user ID; with their username, for the file.
    Person { id: String, username: String },
    /// A group chat, by room ID; with its name on the server, for the file.
    Room { id: String, name: String },
}

impl Subject {
    /// What a room's dialog edits: a 1:1 DM's other person, or a group
    /// chat. `None` for your note to self and for group DMs.
    pub fn of(room: &RoomEntry, me: &str) -> Option<Self> {
        match room.subscription.kind {
            RoomKind::Direct => {
                let mut others = room.members.iter().filter(|id| *id != me);
                match (others.next(), others.next()) {
                    (Some(id), None) => Some(Subject::Person {
                        id: id.clone(),
                        username: room.subscription.name.clone(),
                    }),
                    _ => None,
                }
            }
            RoomKind::Channel | RoomKind::Group => Some(Subject::Room {
                id: room.id().to_owned(),
                name: room.subscription.name.clone(),
            }),
            RoomKind::Livechat | RoomKind::Unknown => None,
        }
    }

    fn picture_file(&self) -> String {
        match self {
            Subject::Person { id, .. } => format!("person-{}.png", safe(id)),
            Subject::Room { id, .. } => format!("room-{}.png", safe(id)),
        }
    }
}

/// An ID as a file name: Rocket.Chat's IDs are letters and digits already.
fn safe(id: &str) -> String {
    id.chars().filter(char::is_ascii_alphanumeric).collect()
}

/// `names.json`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Names {
    #[serde(default)]
    people: HashMap<String, PersonName>,
    #[serde(default)]
    rooms: HashMap<String, RoomName>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PersonName {
    /// Their username when you chose, so the file says who.
    username: String,
    name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct RoomName {
    /// Its name on the server when you chose, so the file says which.
    was: String,
    name: String,
}

pub struct Overrides {
    /// The server's overrides folder; `None` if this system has none.
    dir: Option<PathBuf>,
    names: Names,
    pictures: HashMap<String, Arc<Image>>,
}

impl Overrides {
    /// Reads what's there for `server`. Small files: read at once.
    pub fn load(server: &str) -> Self {
        let dir = overrides_dir(server);
        let names: Names = dir
            .as_ref()
            .and_then(|dir| std::fs::read(dir.join("names.json")).ok())
            .and_then(|bytes| match serde_json::from_slice(&bytes) {
                Ok(names) => Some(names),
                Err(error) => {
                    log::warn!("your names for people couldn't be read: {error}");
                    None
                }
            })
            .unwrap_or_default();
        let mut pictures = HashMap::new();
        if let Some(Ok(entries)) = dir
            .as_ref()
            .map(|dir| std::fs::read_dir(dir.join("pictures")))
        {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Ok(bytes) = std::fs::read(entry.path()) {
                    pictures.insert(name, Arc::new(Image::from_bytes(ImageFormat::Png, bytes)));
                }
            }
        }
        log::debug!(
            "overrides: {} names for people, {} for group chats, {} pictures, from {:?}",
            names.people.len(),
            names.rooms.len(),
            pictures.len(),
            dir
        );
        Self {
            dir,
            names,
            pictures,
        }
    }

    /// Your name for a person, by user ID.
    pub fn person_name(&self, id: &str) -> Option<&str> {
        self.names.people.get(id).map(|person| person.name.as_str())
    }

    /// Your picture for a person, by user ID.
    pub fn person_picture(&self, id: &str) -> Option<Arc<Image>> {
        self.pictures
            .get(&format!("person-{}.png", safe(id)))
            .cloned()
    }

    /// Your name for what `subject` is.
    pub fn name(&self, subject: &Subject) -> Option<&str> {
        match subject {
            Subject::Person { id, .. } => self.person_name(id),
            Subject::Room { id, .. } => self.names.rooms.get(id).map(|room| room.name.as_str()),
        }
    }

    pub fn picture(&self, subject: &Subject) -> Option<Arc<Image>> {
        self.pictures.get(&subject.picture_file()).cloned()
    }

    /// The name to show for a room in the sidebar, the header and the
    /// finder: yours for its person or for the group, if you gave one.
    pub fn room_name(&self, room: &RoomEntry, me: &str) -> Option<&str> {
        self.name(&Subject::of(room, me)?)
    }

    /// Sets (or with `None` or blank, clears) your name for `subject`, and
    /// saves.
    pub fn set_name(
        &mut self,
        subject: &Subject,
        name: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let name = name.map(str::trim).filter(|name| !name.is_empty());
        log::debug!(
            "overrides: {} your name for {subject:?}",
            if name.is_some() {
                "setting"
            } else {
                "clearing"
            }
        );
        match (subject, name) {
            (Subject::Person { id, username }, Some(name)) => {
                self.names.people.insert(
                    id.clone(),
                    PersonName {
                        username: username.clone(),
                        name: name.to_owned(),
                    },
                );
            }
            (Subject::Person { id, .. }, None) => {
                self.names.people.remove(id);
            }
            (Subject::Room { id, name: was }, Some(name)) => {
                self.names.rooms.insert(
                    id.clone(),
                    RoomName {
                        was: was.clone(),
                        name: name.to_owned(),
                    },
                );
            }
            (Subject::Room { id, .. }, None) => {
                self.names.rooms.remove(id);
            }
        }
        cx.notify();
        self.save_names()
    }

    fn save_names(&self) -> Result<(), String> {
        let dir = self.dir.as_ref().ok_or("there's no folder for settings")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let json = serde_json::to_vec_pretty(&self.names).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("names.json"), json).map_err(|e| e.to_string())
    }

    /// Makes the picture at `from` yours for `subject`: shrunk to avatar
    /// size and saved as PNG. Says why, if it isn't a picture.
    pub fn set_picture(
        &mut self,
        subject: &Subject,
        from: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(dir) = self.dir.clone() else {
            return Task::ready(Err("there's no folder for settings".into()));
        };
        let file = subject.picture_file();
        cx.spawn(async move |this, cx| {
            let png = cx
                .background_spawn({
                    let to = dir.join("pictures").join(&file);
                    async move { save_picture(&from, &to) }
                })
                .await?;
            log::debug!("overrides: picture {file} saved, {} bytes", png.len());
            _ = this.update(cx, |this, cx| {
                this.pictures
                    .insert(file, Arc::new(Image::from_bytes(ImageFormat::Png, png)));
                cx.notify();
            });
            Ok(())
        })
    }

    pub fn remove_picture(
        &mut self,
        subject: &Subject,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let file = subject.picture_file();
        log::debug!("overrides: removing picture {file}");
        self.pictures.remove(&file);
        cx.notify();
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        match std::fs::remove_file(dir.join("pictures").join(file)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Reads a picture, crops it to a centred square, shrinks it to avatar
/// size, and writes it to `to` as PNG; returns the PNG.
fn save_picture(from: &Path, to: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(from).map_err(|e| format!("Can't read it: {e}"))?;
    let picture = image::load_from_memory(&bytes)
        .map_err(|_| "Not a picture rockchat can read (PNG, JPEG, GIF or WebP)".to_owned())?;
    let small = picture.resize_to_fill(
        MAX_PIXELS,
        MAX_PIXELS,
        image::imageops::FilterType::Lanczos3,
    );
    let mut png = Vec::new();
    small
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    std::fs::write(to, &png).map_err(|e| e.to_string())?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::overrides_dir;
    // Not `super::*`: that brings GPUI's own `test` attribute along.
    use super::{Names, PersonName, Subject};
    use crate::room_list::RoomEntry;
    use rocketchat_api::room::Subscription;

    /// A room of `kind`: "d" (DM) or "p" (group).
    fn room(kind: &str, name: &str, members: &[&str]) -> RoomEntry {
        let subscription: Subscription = serde_json::from_value(serde_json::json!({
            "rid": "room1", "t": kind, "name": name,
        }))
        .unwrap();
        RoomEntry {
            subscription,
            last_message_at: None,
            members: members.iter().map(|id| id.to_string()).collect(),
        }
    }

    #[test]
    fn a_folder_per_server() {
        let dir = overrides_dir("https://chat.example.com/").unwrap();
        assert!(dir.ends_with("rockchat/overrides/chat.example.com"));
        let dir = overrides_dir("http://localhost:3000").unwrap();
        assert!(dir.ends_with("rockchat/overrides/localhost_3000"));
    }

    #[test]
    fn what_a_room_is_about() {
        let dm = room("d", "gracem", &["me", "grace"]);
        assert_eq!(
            Subject::of(&dm, "me"),
            Some(Subject::Person {
                id: "grace".into(),
                username: "gracem".into()
            })
        );
        // Your note to self, and a DM whose members aren't known yet.
        assert_eq!(Subject::of(&room("d", "me", &["me"]), "me"), None);
        assert_eq!(Subject::of(&room("d", "gracem", &[]), "me"), None);
        let group = room("p", "design", &[]);
        assert_eq!(
            Subject::of(&group, "me"),
            Some(Subject::Room {
                id: "room1".into(),
                name: "design".into()
            })
        );
    }

    #[test]
    fn names_file_round_trips() {
        let mut names = Names::default();
        names.people.insert(
            "grace".into(),
            PersonName {
                username: "gracem".into(),
                name: "Grace from design".into(),
            },
        );
        let json = serde_json::to_vec(&names).unwrap();
        assert_eq!(serde_json::from_slice::<Names>(&json).unwrap(), names);
        // An empty or older file still reads.
        assert_eq!(
            serde_json::from_slice::<Names>(b"{}").unwrap(),
            Names::default()
        );
    }
}
