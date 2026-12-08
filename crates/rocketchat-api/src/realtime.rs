//! The realtime connection: a websocket the server pushes events through.
//!
//! [`Realtime::connect`] opens it, logs in with a [`Session`]'s token, and
//! returns two halves:
//! - a [`Realtime`] handle, to subscribe to things. Cheap to clone; the
//!   connection closes when the last clone is dropped;
//! - [`Events`], to read what the server pushes, one at a time.
//!
//! A background task owns the socket: it answers the server's pings, hands
//! answers to whoever is waiting for them, and turns the rest into [`Event`]s.
//!
//! ```text
//!  Realtime ──commands──► ┌─────────────────┐ ◄──► websocket
//!  Events ◄────events──── │ background task │
//!                         └─────────────────┘
//! ```

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use rustls_platform_verifier::BuilderVerifierExt as _;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use crate::Session;
use crate::ddp::{self, Fields, Incoming, MethodError};
use crate::error::Error;
use crate::message::Message;
use crate::room::{Room, Subscription};

/// How long to wait for the handshake or an answer.
const TIMEOUT: Duration = Duration::from_secs(30);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Reply = oneshot::Sender<Result<Value, MethodError>>;

/// Something the server pushed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A new message in a room from [`Realtime::subscribe_room`], or a change
    /// to one: an edit (`edited_at` set), or a deletion that left an `rm`
    /// placeholder. Replace any message with the same ID.
    Message(Message),
    /// A message was deleted outright, in a room from [`Realtime::subscribe_room`].
    MessageDeleted { room_id: String, message_id: String },
    /// One of the user's subscriptions was added or changed: unread count,
    /// last seen, a new DM... Needs [`Realtime::subscribe_room_list`].
    SubscriptionChanged(Subscription),
    /// The user left a room, or was removed. Needs [`Realtime::subscribe_room_list`].
    SubscriptionRemoved { room_id: String },
    /// A room was added or changed, e.g. a new last-message time.
    /// Needs [`Realtime::subscribe_room_list`].
    RoomChanged(Room),
    /// A room was deleted. Needs [`Realtime::subscribe_room_list`].
    RoomRemoved { room_id: String },
    /// The server pinged and was answered. Shows the connection is alive.
    Ping,
    /// A message this library doesn't understand, as received. Useful for
    /// debugging; safe to ignore.
    Raw(String),
    /// The server or the network ended the connection; this is the last
    /// event. `error` says why, if it didn't close normally. (When the
    /// connection ends because every [`Realtime`] handle was dropped, the
    /// events just end, without this.)
    Disconnected { error: Option<Error> },
}

/// A handle to an open, logged-in realtime connection.
///
/// Clones share the connection, which closes when the last one is dropped.
#[derive(Clone)]
pub struct Realtime {
    inner: Arc<Inner>,
}

struct Inner {
    commands: mpsc::UnboundedSender<Command>,
    next_id: AtomicU64,
    user_id: String,
    /// The subscription IDs behind each [`Realtime::subscribe_room`], to undo them.
    rooms: Mutex<HashMap<String, Vec<String>>>,
}

/// The events of a realtime connection, in the order they arrived.
pub struct Events {
    events: mpsc::UnboundedReceiver<Event>,
}

impl Events {
    /// The next event, waiting for one if need be. `None` once the
    /// connection is gone and every event has been read.
    ///
    /// Keep reading: events queue up until they're read.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }
}

/// What the handle asks the background task to do.
enum Command {
    /// Send a frame and pass on the answer with the same `id`: a method's
    /// `result`, or a subscription's `ready` / `nosub`.
    Request {
        id: String,
        frame: String,
        reply: Reply,
    },
    /// Send a frame; no answer expected.
    Send(String),
}

impl Realtime {
    /// Connects to the session's server and logs in with its token.
    ///
    /// Must be called within a tokio runtime: the connection runs on a task.
    pub async fn connect(session: &Session) -> Result<(Realtime, Events), Error> {
        let url = websocket_url(session.client().server());
        let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
            url,
            None,
            false,
            Some(tls_connector()?),
        )
        .await?;

        tokio::time::timeout(TIMEOUT, handshake(&mut socket))
            .await
            .map_err(|_| Error::Timeout)??;

        let (commands, command_rx) = mpsc::unbounded_channel();
        let (event_tx, events) = mpsc::unbounded_channel();
        tokio::spawn(run(socket, command_rx, event_tx));

        let next_id = AtomicU64::new(1);
        let token = &session.credentials().auth_token;
        let result = request(&commands, &next_id, |id| {
            ddp::method(id, "login", json!([{ "resume": token }]))
        })
        .await?;
        let user_id = result["id"]
            .as_str()
            .ok_or_else(|| Error::Protocol(format!("login result without an id: {result}")))?
            .to_owned();

        let inner = Inner {
            commands,
            next_id,
            user_id,
            rooms: Mutex::default(),
        };
        Ok((
            Realtime {
                inner: Arc::new(inner),
            },
            Events { events },
        ))
    }

    /// The logged-in user's ID, as the server confirmed it.
    pub fn user_id(&self) -> &str {
        &self.inner.user_id
    }

    /// Starts [`Event::Message`] and [`Event::MessageDeleted`] events for a room.
    /// Subscribing to a room twice does nothing the second time.
    pub async fn subscribe_room(&self, room_id: &str) -> Result<(), Error> {
        {
            let mut rooms = self.inner.rooms.lock().unwrap();
            if rooms.contains_key(room_id) {
                return Ok(());
            }
            rooms.insert(room_id.to_owned(), Vec::new());
        }

        let streams = [
            ("stream-room-messages", room_id.to_owned()),
            ("stream-notify-room", format!("{room_id}/deleteMessage")),
        ];
        for (name, event) in streams {
            match self.subscribe(name, &event).await {
                Ok(id) => {
                    if let Some(ids) = self.inner.rooms.lock().unwrap().get_mut(room_id) {
                        ids.push(id);
                    }
                }
                Err(error) => {
                    // Undo the half that worked, so a retry starts clean.
                    self.unsubscribe_room(room_id);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Stops a room's events. The server forgets the subscriptions too:
    /// otherwise a later [`Self::subscribe_room`] would deliver everything twice.
    pub fn unsubscribe_room(&self, room_id: &str) {
        let ids = self.inner.rooms.lock().unwrap().remove(room_id);
        for id in ids.into_iter().flatten() {
            _ = self.inner.commands.send(Command::Send(ddp::unsub(&id)));
        }
    }

    /// Starts the room-list events: [`Event::SubscriptionChanged`],
    /// [`Event::RoomChanged`] and their removals, for all the user's rooms.
    pub async fn subscribe_room_list(&self) -> Result<(), Error> {
        let user = &self.inner.user_id;
        for event in ["subscriptions-changed", "rooms-changed"] {
            self.subscribe("stream-notify-user", &format!("{user}/{event}"))
                .await?;
        }
        Ok(())
    }

    /// Subscribes to one event of a stream; returns the subscription's ID.
    async fn subscribe(&self, stream: &str, event: &str) -> Result<String, Error> {
        let mut sub_id = String::new();
        request(&self.inner.commands, &self.inner.next_id, |id| {
            sub_id = id.to_owned();
            // `false`: Rocket.Chat's "use collection" flag; clients send false.
            ddp::sub(id, stream, json!([event, false]))
        })
        .await?;
        Ok(sub_id)
    }
}

/// Sends a frame built for a fresh ID, and waits for the answer with that ID.
async fn request(
    commands: &mpsc::UnboundedSender<Command>,
    next_id: &AtomicU64,
    frame: impl FnOnce(&str) -> String,
) -> Result<Value, Error> {
    let id = next_id.fetch_add(1, Ordering::Relaxed).to_string();
    let (reply, answer) = oneshot::channel();
    let frame = frame(&id);
    commands
        .send(Command::Request { id, frame, reply })
        .map_err(|_| Error::Disconnected)?;

    match tokio::time::timeout(TIMEOUT, answer).await {
        Err(_) => Err(Error::Timeout),
        // The task dropped `reply`: the connection closed first.
        Ok(Err(_)) => Err(Error::Disconnected),
        Ok(Ok(result)) => Ok(result?),
    }
}

/// `https://chat.example.com` → `wss://chat.example.com/websocket`.
fn websocket_url(server: &str) -> String {
    let rest = server
        .strip_prefix("https://")
        .map(|rest| format!("wss://{rest}"))
        .or_else(|| {
            server
                .strip_prefix("http://")
                .map(|rest| format!("ws://{rest}"))
        })
        .unwrap_or_else(|| server.to_owned());
    format!("{rest}/websocket")
}

/// TLS checked against the operating system's certificates, as reqwest does.
fn tls_connector() -> Result<Connector, Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_platform_verifier())
        .map_err(|error| Error::Protocol(format!("TLS setup failed: {error}")))?
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config)))
}

/// Says hello and waits for `connected`.
async fn handshake(socket: &mut Socket) -> Result<(), Error> {
    socket.send(Frame::text(ddp::connect())).await?;
    while let Some(frame) = socket.next().await {
        let Frame::Text(text) = frame? else { continue };
        match Incoming::parse(&text) {
            Incoming::Connected => return Ok(()),
            Incoming::Failed { version } => {
                return Err(Error::Protocol(format!(
                    "server wants DDP version {version:?}"
                )));
            }
            // e.g. `{"server_id":"0"}`, sent before `connected`.
            _ => {}
        }
    }
    Err(Error::Disconnected)
}

/// The background task: owns the socket until it closes or every `Realtime`
/// handle is dropped.
async fn run(
    mut socket: Socket,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
) {
    // Requests waiting for their answer, by id.
    let mut pending: HashMap<String, Reply> = HashMap::new();

    let error = loop {
        // Wait for whichever comes first: something from the server, or a command.
        tokio::select! {
            frame = socket.next() => {
                let text = match frame {
                    None => break None,
                    Some(Err(error)) => break Some(error.into()),
                    Some(Ok(Frame::Text(text))) => text,
                    Some(Ok(Frame::Close(_))) => break None,
                    // Websocket-level pings are answered by tungstenite itself.
                    Some(Ok(_)) => continue,
                };
                match Incoming::parse(&text) {
                    Incoming::Ping { id } => {
                        if let Err(error) = socket.send(Frame::text(ddp::pong(id.as_deref()))).await {
                            break Some(error.into());
                        }
                        _ = events.send(Event::Ping);
                    }
                    Incoming::Result { id, result, error } => {
                        if let Some(reply) = pending.remove(&id) {
                            _ = reply.send(match error {
                                Some(error) => Err(error),
                                None => Ok(result),
                            });
                        }
                    }
                    Incoming::Ready { subs } => {
                        for id in subs {
                            if let Some(reply) = pending.remove(&id) {
                                _ = reply.send(Ok(Value::Null));
                            }
                        }
                    }
                    Incoming::Nosub { id, error } => {
                        // Only a refused subscription has someone waiting; the
                        // answer to our own `unsub` doesn't.
                        if let Some(reply) = pending.remove(&id) {
                            _ = reply.send(Err(error.unwrap_or_else(|| MethodError {
                                error: Value::from("nosub"),
                                reason: Some("subscription refused".into()),
                                message: None,
                            })));
                        }
                    }
                    Incoming::Changed { collection, fields: Some(fields) } => {
                        let event = to_event(&collection, fields)
                            .unwrap_or_else(|| Event::Raw(text.to_string()));
                        _ = events.send(event);
                    }
                    // Meteor bookkeeping, e.g. `updated` after a method call,
                    // or `added` for the user's own record after login.
                    Incoming::Changed { fields: None, .. }
                    | Incoming::Connected
                    | Incoming::Failed { .. }
                    | Incoming::Other => {}
                }
            }
            command = commands.recv() => match command {
                // Every handle was dropped: say goodbye and stop.
                None => {
                    _ = socket.close(None).await;
                    return;
                }
                Some(Command::Request { id, frame, reply }) => {
                    if let Err(error) = socket.send(Frame::text(frame)).await {
                        break Some(error.into());
                    }
                    pending.insert(id, reply);
                }
                Some(Command::Send(frame)) => {
                    if let Err(error) = socket.send(Frame::text(frame)).await {
                        break Some(error.into());
                    }
                }
            },
        }
    };

    // Dropping `pending` tells every waiting caller the connection closed.
    _ = events.send(Event::Disconnected { error });
}

/// Turns a stream event into an [`Event`]; `None` if it isn't one we know.
fn to_event(collection: &str, fields: Fields) -> Option<Event> {
    let mut args = fields.args.into_iter();
    match collection {
        // eventName: the room ID; args: [message].
        "stream-room-messages" => serde_json::from_value(args.next()?)
            .ok()
            .map(Event::Message),
        // eventName: "<roomId>/deleteMessage"; args: [{ "_id": ... }].
        "stream-notify-room" => {
            let room_id = fields.event_name.strip_suffix("/deleteMessage")?;
            let message_id = args.next()?.get("_id")?.as_str()?.to_owned();
            Some(Event::MessageDeleted {
                room_id: room_id.to_owned(),
                message_id,
            })
        }
        // eventName: "<userId>/subscriptions-changed" or ".../rooms-changed";
        // args: ["inserted" | "updated" | "removed", record].
        "stream-notify-user" => {
            let (_, event) = fields.event_name.split_once('/')?;
            let action = args.next()?;
            let record = args.next()?;
            let removed = action.as_str()? == "removed";
            match event {
                "subscriptions-changed" if removed => Some(Event::SubscriptionRemoved {
                    room_id: record.get("rid")?.as_str()?.to_owned(),
                }),
                "subscriptions-changed" => serde_json::from_value(record)
                    .ok()
                    .map(Event::SubscriptionChanged),
                "rooms-changed" if removed => Some(Event::RoomRemoved {
                    room_id: record.get("_id")?.as_str()?.to_owned(),
                }),
                "rooms-changed" => serde_json::from_value(record).ok().map(Event::RoomChanged),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(collection: &str, event_name: &str, args: Value) -> Option<Event> {
        let fields = serde_json::from_value(json!({ "eventName": event_name, "args": args }));
        to_event(collection, fields.unwrap())
    }

    #[test]
    fn websocket_urls() {
        assert_eq!(
            websocket_url("https://chat.example.com"),
            "wss://chat.example.com/websocket"
        );
        assert_eq!(
            websocket_url("http://localhost:3000/chat"),
            "ws://localhost:3000/chat/websocket"
        );
    }

    #[test]
    fn room_messages() {
        // Realtime sends dates as EJSON.
        let message = json!({
            "_id": "m", "rid": "ROOM", "msg": "hi",
            "ts": { "$date": 1481287851555_i64 },
            "u": { "_id": "u", "username": "alice" }
        });
        let Some(Event::Message(message)) = event("stream-room-messages", "ROOM", json!([message]))
        else {
            panic!("not a message");
        };
        assert_eq!(message.text, "hi");

        let Some(Event::MessageDeleted {
            room_id,
            message_id,
        }) = event(
            "stream-notify-room",
            "ROOM/deleteMessage",
            json!([{ "_id": "m" }]),
        )
        else {
            panic!("not a deletion");
        };
        assert_eq!((room_id.as_str(), message_id.as_str()), ("ROOM", "m"));
    }

    #[test]
    fn room_list_changes() {
        let subscription = json!({ "rid": "ROOM", "t": "d", "name": "alice", "unread": 2 });
        let Some(Event::SubscriptionChanged(changed)) = event(
            "stream-notify-user",
            "ME/subscriptions-changed",
            json!(["updated", subscription]),
        ) else {
            panic!("not a subscription change");
        };
        assert_eq!(changed.unread, 2);

        assert!(matches!(
            event(
                "stream-notify-user",
                "ME/subscriptions-changed",
                json!(["removed", { "_id": "s", "rid": "ROOM" }]),
            ),
            Some(Event::SubscriptionRemoved { room_id }) if room_id == "ROOM"
        ));

        let room = json!({ "_id": "ROOM", "t": "p", "lm": { "$date": 1481287851555_i64 } });
        let Some(Event::RoomChanged(room)) = event(
            "stream-notify-user",
            "ME/rooms-changed",
            json!(["updated", room]),
        ) else {
            panic!("not a room change");
        };
        assert!(room.last_message_at.is_some());
    }

    #[test]
    fn unknown_events_are_none() {
        assert!(event("stream-notify-user", "ME/notification", json!([{}])).is_none());
        assert!(
            event(
                "stream-room-messages",
                "ROOM",
                json!([{ "not": "a message" }])
            )
            .is_none()
        );
    }
}
