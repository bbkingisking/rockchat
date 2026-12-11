//! Readies rooms you aren't looking at, so they open at once with what's
//! new: when a room gets a message, its new messages are fetched into the
//! cache in the background, as opening it would fetch them. Opening it then
//! shows them straight from the cache, and its own sync finds little or
//! nothing left to fetch.
//!
//! With them, the pictures they need from our own server (avatars, the
//! pictures sent, custom emoji), as an open room would ask for: for what's
//! new, or a first page's newest screenful. Link previews' pictures come
//! from other people's servers, so those wait until the room is opened.
//!
//! One room at a time, in the order asked: a burst of messages across many
//! rooms becomes a short queue of small requests, not a flood. Failing is
//! fine: the room fetches what it needs when opened, as it always did.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use gpui_kit::{Context, Entity, Task};
use rocketchat_api::Session;
use rocketchat_api::message::Message;
use rocketchat_api::room::RoomKind;

use crate::attachments::Attachments;
use crate::avatars::Avatars;
use crate::cache::Cache;
use crate::emoji::CustomEmojis;
use crate::room_view::{self, PAGE};
use crate::tokio_bridge;

/// Of a first page, how many of the newest get their pictures: about what
/// opening the room shows. The older ones get theirs as you scroll to them.
const PICTURED: usize = 15;

pub struct Prefetch {
    session: Session,
    cache: Rc<Cache>,
    avatars: Entity<Avatars>,
    attachments: Entity<Attachments>,
    emoji: Entity<CustomEmojis>,
    /// Rooms waiting their turn: ID and kind (the kind picks the endpoint).
    waiting: VecDeque<(String, RoomKind)>,
    /// The work on the room being readied.
    running: Option<Task<()>>,
    /// The room open in the workspace, if any: it keeps its own copy up to
    /// date, so it's left alone. Shared with the work under way, which
    /// checks it before writing what it fetched.
    open: Rc<RefCell<Option<String>>>,
}

impl Prefetch {
    pub fn new(
        session: Session,
        cache: Rc<Cache>,
        avatars: Entity<Avatars>,
        attachments: Entity<Attachments>,
        emoji: Entity<CustomEmojis>,
    ) -> Self {
        Self {
            session,
            cache,
            avatars,
            attachments,
            emoji,
            waiting: VecDeque::new(),
            running: None,
            open: Rc::default(),
        }
    }

    /// The room now open: it's taken off the queue, and work on it under
    /// way writes nothing (the room may have stored newer than it found).
    pub fn opened(&mut self, room_id: &str) {
        self.waiting.retain(|(id, _)| id != room_id);
        *self.open.borrow_mut() = Some(room_id.to_owned());
    }

    /// Asks for a room to be readied. A room already waiting keeps its place;
    /// one being readied right now goes in again, for what came meanwhile.
    pub fn want(&mut self, room_id: &str, kind: RoomKind, cx: &mut Context<Self>) {
        if self.waiting.iter().any(|(id, _)| id == room_id) {
            return;
        }
        log::debug!("prefetch: room {room_id} queued");
        self.waiting.push_back((room_id.to_owned(), kind));
        self.next(cx);
    }

    /// Starts on the next room, unless one is under way.
    fn next(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some((room_id, kind)) = self.waiting.pop_front() else {
            return;
        };
        let session = self.session.clone();
        let cache = self.cache.clone();
        let open = self.open.clone();
        self.running = Some(cx.spawn(async move |this, cx| {
            let stored = ready(session, &cache, &open, &room_id, kind).await;
            _ = this.update(cx, |this, cx| {
                if !stored.is_empty() {
                    log::debug!(
                        "prefetch: room {room_id}: asking for the pictures of {} messages",
                        stored.len()
                    );
                    room_view::want_pictures(
                        &stored,
                        &this.avatars,
                        &this.attachments,
                        &this.emoji,
                        cx,
                    );
                }
                this.running = None;
                this.next(cx);
            });
        }));
    }
}

/// Brings a room's stored copy up to date: what changed since its last sync,
/// or, with nothing stored, its latest page. Returns the messages to fetch
/// pictures for: those that changed, or the page's newest few.
async fn ready(
    session: Session,
    cache: &Cache,
    open: &RefCell<Option<String>>,
    room_id: &str,
    kind: RoomKind,
) -> Vec<Message> {
    // Not open yet (it opens in the background at login): nowhere to keep it.
    if !cache.is_open() {
        log::debug!("prefetch: room {room_id}: the cache isn't open, skipped");
        return Vec::new();
    }
    match cache.stored_room(room_id).synced_at {
        None => fetch_latest(session, cache, open, room_id, kind).await,
        Some(since) => {
            let id = room_id.to_owned();
            let result =
                tokio_bridge::run(async move { session.sync_messages(&id, since).await }).await;
            if opened_meanwhile(open, room_id) {
                return Vec::new();
            }
            match result {
                // As in an open room: never seen, but start afresh rather
                // than leave a gap. The room fetches its latest page when
                // opened.
                Ok(changes) if changes.more => {
                    log::warn!(
                        "prefetch: room {room_id}: the server held changes back; forgetting it"
                    );
                    cache.forget_room(room_id);
                    Vec::new()
                }
                Ok(changes) => {
                    log::debug!(
                        "prefetch: room {room_id}: {} updated, {} deleted",
                        changes.updated.len(),
                        changes.deleted.len()
                    );
                    let newest = changes
                        .updated
                        .iter()
                        .filter_map(|m| m.updated_at)
                        .chain(changes.deleted.iter().map(|d| d.deleted_at))
                        .max();
                    for deleted in &changes.deleted {
                        cache.remove_message(&deleted.id);
                    }
                    cache.merge(room_id, &changes.updated);
                    if let Some(newest) = newest {
                        cache.synced(room_id, newest);
                    }
                    changes.updated
                }
                Err(error) => {
                    log::warn!("prefetch: room {room_id}: couldn't sync: {error}");
                    Vec::new()
                }
            }
        }
    }
}

/// With nothing stored: the room's latest page, stored as its stretch.
/// Returns the page's newest few, for their pictures.
async fn fetch_latest(
    session: Session,
    cache: &Cache,
    open: &RefCell<Option<String>>,
    room_id: &str,
    kind: RoomKind,
) -> Vec<Message> {
    let id = room_id.to_owned();
    let result =
        tokio_bridge::run(async move { session.history(&id, kind, PAGE, None).await }).await;
    if opened_meanwhile(open, room_id) {
        return Vec::new();
    }
    match result {
        Ok(mut messages) => {
            log::debug!(
                "prefetch: room {room_id}: nothing stored, fetched the latest {}",
                messages.len()
            );
            // The server sends newest first; the cache wants oldest first.
            messages.reverse();
            cache.replace_room(room_id, &messages);
            let older = messages.len().saturating_sub(PICTURED);
            messages.split_off(older)
        }
        Err(error) => {
            log::warn!("prefetch: room {room_id}: couldn't fetch: {error}");
            Vec::new()
        }
    }
}

/// Whether the room was opened while its fetch was under way: then what
/// came isn't written, as the open room may have stored newer (its own
/// sync fetches what this would have).
fn opened_meanwhile(open: &RefCell<Option<String>>, room_id: &str) -> bool {
    let opened = open.borrow().as_deref() == Some(room_id);
    if opened {
        log::debug!("prefetch: room {room_id}: opened meanwhile, not writing");
    }
    opened
}
