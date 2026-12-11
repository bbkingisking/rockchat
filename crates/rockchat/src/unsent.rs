//! Messages you wrote that the server doesn't have yet, for every room.
//!
//! Kept by the workspace, not by the open room, so they outlive it: a room
//! switched away from still sends what's waiting, and shows what wasn't
//! sent (with Retry and Delete) when it's opened again. Each room's go one
//! at a time, in the order they were written. Never stored: they're lost
//! on logout or quitting.

use std::collections::HashMap;
use std::time::Instant;

use gpui_kit::{Context, EventEmitter, Task};
use jiff::{SignedDuration, Timestamp};
use rocketchat_api::Session;
use rocketchat_api::message::Message;

use crate::tokio_bridge;

/// How far before a message was written to look for it on the server,
/// when sending it seemed to fail: wide, as the server's clock may differ.
const LOOK_BACK: SignedDuration = SignedDuration::from_mins(10);

/// A message you wrote that the server doesn't have yet. It's in its
/// room's list at once, under an ID made here; the server keeps that ID, so
/// its copy (from the reply or realtime) simply replaces this one.
pub struct Outgoing {
    /// As shown until the server's copy comes.
    pub message: Message,
    /// What goes to the server: the text, after any quote's link.
    text: String,
    /// When it was written, or last retried.
    pub since: Instant,
    pub state: Sending,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sending {
    /// Behind others, sent one at a time to keep them in order.
    Waiting,
    Sent,
    /// The server refused it, or couldn't be reached. Stays until retried
    /// or deleted.
    Failed,
}

/// What happened to a message, for its room's view if it's open.
pub enum UnsentEvent {
    /// The server's copy, from its reply.
    Sent {
        room_id: String,
        message: Box<Message>,
    },
    Failed {
        room_id: String,
        id: String,
    },
}

/// One room's messages on their way, oldest first, and the one being sent.
#[derive(Default)]
struct Queue {
    messages: Vec<Outgoing>,
    sender: Option<Task<()>>,
}

pub struct Unsent {
    session: Session,
    rooms: HashMap<String, Queue>,
}

impl EventEmitter<UnsentEvent> for Unsent {}

impl Unsent {
    pub fn new(session: Session) -> Self {
        Self {
            session,
            rooms: HashMap::new(),
        }
    }

    /// A room's messages on their way, oldest first.
    pub fn in_room(&self, room_id: &str) -> &[Outgoing] {
        self.rooms
            .get(room_id)
            .map_or(&[], |queue| queue.messages.as_slice())
    }

    pub fn has(&self, room_id: &str, id: &str) -> bool {
        self.in_room(room_id).iter().any(|o| o.message.id == id)
    }

    /// Queues a message written in a room; it's sent once those before it
    /// are. Says how many are before it.
    pub fn push(
        &mut self,
        room_id: &str,
        message: Message,
        text: String,
        cx: &mut Context<Self>,
    ) -> usize {
        let queue = self.rooms.entry(room_id.to_owned()).or_default();
        let before = queue.messages.len();
        queue.messages.push(Outgoing {
            message,
            text,
            since: Instant::now(),
            state: Sending::Waiting,
        });
        self.send_next(room_id, cx);
        before
    }

    /// Sends a failed message again, at the end of its room's queue. Gives
    /// it back, as it's now to be shown (at its new time).
    pub fn retry(&mut self, room_id: &str, id: &str, cx: &mut Context<Self>) -> Option<Message> {
        let queue = self.rooms.get_mut(room_id)?;
        let index = queue
            .messages
            .iter()
            .position(|o| o.message.id == id && o.state == Sending::Failed)?;
        log::debug!("unsent: retrying message {id} in room {room_id}");
        let mut outgoing = queue.messages.remove(index);
        outgoing.message.sent_at = Timestamp::now();
        outgoing.since = Instant::now();
        outgoing.state = Sending::Waiting;
        let message = outgoing.message.clone();
        queue.messages.push(outgoing);
        self.send_next(room_id, cx);
        Some(message)
    }

    /// Drops a failed message. Says whether there was one.
    pub fn discard(&mut self, room_id: &str, id: &str) -> bool {
        let Some(queue) = self.rooms.get_mut(room_id) else {
            return false;
        };
        let before = queue.messages.len();
        queue
            .messages
            .retain(|o| !(o.message.id == id && o.state == Sending::Failed));
        let dropped = queue.messages.len() < before;
        if dropped {
            log::debug!("unsent: message {id} in room {room_id} deleted");
        }
        self.forget_if_empty(room_id);
        dropped
    }

    /// The server's copies of these came (realtime, a sync, a reply): no
    /// longer on their way, even one that seemed to fail.
    pub fn arrived<'a>(&mut self, room_id: &str, ids: impl IntoIterator<Item = &'a str>) {
        let Some(queue) = self.rooms.get_mut(room_id) else {
            return;
        };
        let ids: Vec<&str> = ids.into_iter().collect();
        queue
            .messages
            .retain(|o| !ids.contains(&o.message.id.as_str()));
        self.forget_if_empty(room_id);
    }

    /// An empty room's queue goes, unless it's still sending (its reply
    /// finds no entry then, which is fine).
    fn forget_if_empty(&mut self, room_id: &str) {
        if self
            .rooms
            .get(room_id)
            .is_some_and(|queue| queue.messages.is_empty() && queue.sender.is_none())
        {
            self.rooms.remove(room_id);
        }
    }

    /// Sends a room's first waiting message, unless one is on its way.
    fn send_next(&mut self, room_id: &str, cx: &mut Context<Self>) {
        let Some(queue) = self.rooms.get_mut(room_id) else {
            return;
        };
        if queue.sender.is_some() {
            return;
        }
        let Some(next) = queue
            .messages
            .iter_mut()
            .find(|outgoing| outgoing.state == Sending::Waiting)
        else {
            return;
        };
        next.state = Sending::Sent;
        let id = next.message.id.clone();
        let text = next.text.clone();
        let written = next.message.sent_at;
        log::debug!("unsent: sending message {id} in room {room_id}");
        let session = self.session.clone();
        let room_id = room_id.to_owned();
        queue.sender = Some(cx.spawn(async move |this, cx| {
            let (sending, room) = (id.clone(), room_id.clone());
            let result = tokio_bridge::run(async move {
                match session.send_with_id(&room, &sending, &text).await {
                    Ok(message) => Ok(message),
                    // It may have got there, the answer lost on the way
                    // back: then sending it again only gets an error. Ask.
                    Err(error) => {
                        let since = written.checked_sub(LOOK_BACK).unwrap_or(written);
                        match session.sync_messages(&room, since).await {
                            Ok(changes) => changes
                                .updated
                                .into_iter()
                                .find(|m| m.id == sending)
                                .inspect(|_| {
                                    log::debug!(
                                        "unsent: message {sending} wasn't answered, \
                                         but the server has it"
                                    )
                                })
                                .ok_or(error),
                            Err(_) => Err(error),
                        }
                    }
                }
            })
            .await;
            _ = this.update(cx, |this, cx| {
                if let Some(queue) = this.rooms.get_mut(&room_id) {
                    queue.sender = None;
                }
                match result {
                    Ok(message) => {
                        log::debug!("unsent: message {id} in room {room_id} sent");
                        this.arrived(&room_id, [id.as_str()]);
                        cx.emit(UnsentEvent::Sent {
                            room_id: room_id.clone(),
                            message: Box::new(message),
                        });
                    }
                    Err(error) => {
                        log::warn!("unsent: message {id} in room {room_id} not sent: {error}");
                        if let Some(outgoing) = this.rooms.get_mut(&room_id).and_then(|queue| {
                            queue.messages.iter_mut().find(|o| o.message.id == id)
                        }) {
                            outgoing.state = Sending::Failed;
                        }
                        cx.emit(UnsentEvent::Failed {
                            room_id: room_id.clone(),
                            id,
                        });
                    }
                }
                this.send_next(&room_id, cx);
                this.forget_if_empty(&room_id);
                cx.notify();
            });
        }));
    }
}
