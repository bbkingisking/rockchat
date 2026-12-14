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
//!
//! The task also keeps the connection going. If the server goes quiet for
//! longer than [`SILENCE`] or the connection breaks, it reports
//! [`Event::ConnectionLost`], reconnects (waiting longer after each failed
//! try, up to [`MAX_RETRY_DELAY`]), logs in again, restores every
//! subscription, and reports [`Event::Reconnected`]. Events sent meanwhile
//! are lost: refetch over REST what you show. It gives up only if the token
//! stopped working: [`Event::Stopped`].

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use rustls_platform_verifier::BuilderVerifierExt as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use crate::Session;
use crate::ddp::{self, Fields, Incoming, MethodError};
use crate::error::Error;
use crate::message::Message;
use crate::notification::Notification;
use crate::room::{Room, Subscription};
use crate::user::Presence;

/// How long to wait for connecting (with the handshake and login), or an answer.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The server pings every 30 seconds; hearing nothing for this long means
/// the connection is dead, even if the network hasn't said so.
pub const SILENCE: Duration = Duration::from_secs(60);
/// The longest wait between reconnection attempts.
pub const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Reply = oneshot::Sender<Result<Value, Error>>;

/// Something the server pushed, or news about the connection.
#[derive(Debug)]
#[non_exhaustive]
// Messages are most of what arrives, so the size is theirs; boxing them would
// only add an allocation to each.
#[allow(clippy::large_enum_variant)]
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
    /// Someone's status changed (online, away...). Needs
    /// [`Realtime::subscribe_presence`].
    UserStatus(Presence),
    /// Something the server says this user should be notified about, by its
    /// notification preferences. Needs [`Realtime::subscribe_notifications`].
    Notification(Notification),
    /// The server pinged and was answered. Shows the connection is alive.
    Ping,
    /// A message this library doesn't understand, as received. Useful for
    /// debugging; safe to ignore.
    Raw(String),
    /// The connection broke (`error` says why, if known). Reconnecting has
    /// started; [`Event::Reconnected`] follows once it works.
    ConnectionLost { error: Option<Error> },
    /// Connected again, logged in, every subscription restored. Anything that
    /// happened while disconnected was missed: refetch it over REST.
    Reconnected,
    /// The token no longer works, so reconnecting is pointless; this is the
    /// last event. Log in again (see [`Error::is_logged_out`]).
    Stopped { error: Error },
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
    user_id: String,
}

/// The events of a realtime connection, in the order they arrived.
pub struct Events {
    events: mpsc::UnboundedReceiver<Event>,
}

impl Events {
    /// The next event, waiting for one if need be. `None` once the
    /// connection is closed for good and every event has been read.
    ///
    /// Keep reading: events queue up until they're read.
    ///
    /// Unlike the rest of the library, this needs no tokio runtime: it can
    /// be awaited from any executor (e.g. a GUI's).
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }
}

/// One subscription: a stream and one event on it, e.g.
/// `("stream-room-messages", "<roomId>")`.
type Stream = (&'static str, String);

/// What the handle asks the background task to do.
enum Command {
    /// Subscribe (if not already), and keep the subscription across reconnects.
    Subscribe { stream: Stream, reply: Reply },
    /// Unsubscribe, on the server too.
    Unsubscribe { stream: Stream },
}

impl Realtime {
    /// Connects to the session's server and logs in with its token. Through
    /// the system's proxy, if it says to use one, as REST requests go (see
    /// [`proxy_for`]); only `http://` proxies.
    ///
    /// Must be called within a tokio runtime: the connection runs on a task.
    /// Fails if the first attempt does; after that, it reconnects by itself.
    pub async fn connect(session: &Session) -> Result<(Realtime, Events), Error> {
        let server = Server {
            url: websocket_url(session.client().server()),
            token: session.credentials().auth_token.clone(),
        };
        let (socket, user_id) = server.open().await?;

        let (commands, command_rx) = mpsc::unbounded_channel();
        let (event_tx, events) = mpsc::unbounded_channel();
        let task = Task {
            server,
            commands: command_rx,
            events: event_tx,
            streams: HashMap::new(),
            pending: HashMap::new(),
            next_id: 1,
        };
        tokio::spawn(task.run(socket));

        let inner = Inner { commands, user_id };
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
        let streams = room_streams(room_id);
        for stream in streams.clone() {
            if let Err(error) = self.subscribe(stream).await {
                // Undo the half that worked, so a retry starts clean.
                self.unsubscribe_room(room_id);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Stops a room's events. The server forgets the subscriptions too:
    /// otherwise a later [`Self::subscribe_room`] would deliver everything twice.
    pub fn unsubscribe_room(&self, room_id: &str) {
        for stream in room_streams(room_id) {
            _ = self.inner.commands.send(Command::Unsubscribe { stream });
        }
    }

    /// Starts the room-list events: [`Event::SubscriptionChanged`],
    /// [`Event::RoomChanged`] and their removals, for all the user's rooms.
    pub async fn subscribe_room_list(&self) -> Result<(), Error> {
        let user = &self.inner.user_id;
        for event in ["subscriptions-changed", "rooms-changed"] {
            self.subscribe(("stream-notify-user", format!("{user}/{event}")))
                .await?;
        }
        Ok(())
    }

    /// Starts [`Event::Notification`] events: what the server would notify
    /// this user about (DMs, mentions, ...), as its preferences say.
    pub async fn subscribe_notifications(&self) -> Result<(), Error> {
        let user = &self.inner.user_id;
        self.subscribe(("stream-notify-user", format!("{user}/notification")))
            .await
    }

    /// Starts [`Event::UserStatus`] events: everyone's status changes.
    pub async fn subscribe_presence(&self) -> Result<(), Error> {
        self.subscribe(("stream-notify-logged", "user-status".to_owned()))
            .await
    }

    /// Subscribes to one stream event, waiting until the server confirms.
    async fn subscribe(&self, stream: Stream) -> Result<(), Error> {
        let (reply, answer) = oneshot::channel();
        self.inner
            .commands
            .send(Command::Subscribe { stream, reply })
            .map_err(|_| Error::Disconnected)?;
        match tokio::time::timeout(TIMEOUT, answer).await {
            Err(_) => Err(Error::Timeout),
            // The task dropped `reply`: the connection closed first.
            Ok(Err(_)) => Err(Error::Disconnected),
            Ok(Ok(result)) => result.map(drop),
        }
    }
}

/// The two streams behind a room: new and changed messages, and deletions.
fn room_streams(room_id: &str) -> [Stream; 2] {
    [
        ("stream-room-messages", room_id.to_owned()),
        ("stream-notify-room", format!("{room_id}/deleteMessage")),
    ]
}

/// Where to connect, and how to log in: all a reconnect needs.
struct Server {
    url: String,
    token: String,
}

impl Server {
    /// Connects, says hello, and logs in, all within [`TIMEOUT`]. Returns
    /// the socket and the user's ID.
    async fn open(&self) -> Result<(Socket, String), Error> {
        let open = async {
            let stream = connect_tcp(&self.url).await?;
            let (mut socket, _) = tokio_tungstenite::client_async_tls_with_config(
                &self.url,
                stream,
                None,
                Some(tls_connector()?),
            )
            .await?;
            let user_id = self.greet(&mut socket).await?;
            Ok((socket, user_id))
        };
        tokio::time::timeout(TIMEOUT, open)
            .await
            .map_err(|_| Error::Timeout)?
    }

    /// The handshake, then the login, before the task takes over the socket.
    async fn greet(&self, socket: &mut Socket) -> Result<String, Error> {
        socket.send(Frame::text(ddp::connect())).await?;
        let login = json!([{ "resume": self.token }]);
        let mut logging_in = false;
        while let Some(frame) = socket.next().await {
            let Frame::Text(text) = frame? else { continue };
            match Incoming::parse(&text) {
                Incoming::Connected if !logging_in => {
                    socket
                        .send(Frame::text(ddp::method("login", "login", login.clone())))
                        .await?;
                    logging_in = true;
                }
                Incoming::Failed { version } => {
                    return Err(Error::Protocol(format!(
                        "server wants DDP version {version:?}"
                    )));
                }
                Incoming::Ping { id } => {
                    socket.send(Frame::text(ddp::pong(id.as_deref()))).await?;
                }
                Incoming::Result { id, result, error } if id == "login" => {
                    if let Some(error) = error {
                        return Err(error.into());
                    }
                    return result["id"].as_str().map(str::to_owned).ok_or_else(|| {
                        Error::Protocol(format!("login result without an id: {result}"))
                    });
                }
                // e.g. `{"server_id":"0"}` before `connected`, or bookkeeping.
                _ => {}
            }
        }
        Err(Error::Disconnected)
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

/// The proxy the realtime connection to `server` (`https://chat.example.com`)
/// goes through, if the system says to use one (see [`Realtime::connect`]):
/// its address, without any login. For telling the user.
pub fn proxy_for(server: &str) -> Option<String> {
    let uri = server.parse::<http::Uri>().ok()?;
    let proxy = Matcher::from_system().intercept(&uri)?;
    let proxy = proxy.uri();
    Some(format!(
        "{}://{}",
        proxy.scheme_str().unwrap_or("http"),
        proxy
            .authority()
            .map(|authority| authority.as_str())
            .unwrap_or_default()
            .rsplit('@')
            .next()
            .unwrap_or_default()
    ))
}

/// The TCP connection under the websocket at `url` (`wss://host/websocket`):
/// straight to the server, or through a tunnel (`CONNECT`) when the system
/// says to use a proxy. The same rules as reqwest's for REST: `HTTPS_PROXY`,
/// `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY`, as curl reads them, and failing
/// those, the OS's settings (macOS's). Read afresh on each connect.
async fn connect_tcp(url: &str) -> Result<TcpStream, Error> {
    let uri: http::Uri = url
        .parse()
        .map_err(|error| Error::Protocol(format!("not a websocket URL, {url}: {error}")))?;
    let secure = uri.scheme_str() == Some("wss");
    let host = uri
        .host()
        .ok_or_else(|| Error::Protocol(format!("no host in {url}")))?;
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let target = format!("{host}:{port}");
    // The proxy rules are for web addresses: the server's.
    let web = format!("{}://{target}/", if secure { "https" } else { "http" });
    let proxy = web
        .parse::<http::Uri>()
        .ok()
        .and_then(|web| Matcher::from_system().intercept(&web));
    let Some(proxy) = proxy else {
        return TcpStream::connect(&target).await.map_err(io_error);
    };
    tunnel(&proxy, &target).await
}

/// A tunnel to `target` (`host:port`) through an HTTP proxy.
async fn tunnel(proxy: &Intercept, target: &str) -> Result<TcpStream, Error> {
    let uri = proxy.uri();
    if uri.scheme_str() != Some("http") {
        return Err(Error::Proxy(format!(
            "at {uri} isn't an http:// one, the only kind the realtime connection can use"
        )));
    }
    let host = uri
        .host()
        .ok_or_else(|| Error::Proxy(format!("{uri} has no host")))?;
    let address = format!("{host}:{}", uri.port_u16().unwrap_or(80));
    let mut stream = TcpStream::connect(&address).await.map_err(io_error)?;
    let auth = proxy.basic_auth().and_then(|value| value.to_str().ok());
    stream
        .write_all(connect_request(target, auth).as_bytes())
        .await
        .map_err(io_error)?;
    // The answer's head, byte by byte: what follows it is the server's.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 {
            return Err(Error::Proxy(format!(
                "at {address} sent too long an answer"
            )));
        }
        let byte = stream.read_u8().await.map_err(io_error)?;
        head.push(byte);
    }
    tunnel_opened(&String::from_utf8_lossy(&head))
        .map_err(|status| Error::Proxy(format!("at {address} refused: {status}")))?;
    Ok(stream)
}

/// What asks a proxy for a tunnel to `target`, with its login if any (a
/// `Proxy-Authorization` value).
fn connect_request(target: &str, auth: Option<&str>) -> String {
    let auth = auth
        .map(|auth| format!("Proxy-Authorization: {auth}\r\n"))
        .unwrap_or_default();
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n")
}

/// Whether a proxy's answer opens the tunnel (a 2xx); if not, its status
/// line, to show.
fn tunnel_opened(head: &str) -> Result<(), String> {
    let status = head.lines().next().unwrap_or_default().trim();
    let code = status.split_whitespace().nth(1).unwrap_or_default();
    if status.starts_with("HTTP/1.") && code.len() == 3 && code.starts_with('2') {
        Ok(())
    } else {
        Err(status.to_owned())
    }
}

fn io_error(error: std::io::Error) -> Error {
    Error::WebSocket(error.into())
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

/// Why a connection ended.
enum Ended {
    /// Every `Realtime` handle was dropped: stop for good.
    Dropped,
    /// It broke: reconnect.
    Lost(Option<Error>),
}

/// The background task's state, which outlives any one connection.
struct Task {
    server: Server,
    commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
    /// Every subscription, and its ID on the current connection.
    streams: HashMap<Stream, String>,
    /// Subscriptions waiting for the server's `ready`, by ID.
    pending: HashMap<String, Reply>,
    next_id: u64,
}

impl Task {
    /// Serves connection after connection, until dropped or logged out.
    async fn run(mut self, mut socket: Socket) {
        loop {
            match self.serve(&mut socket).await {
                Ended::Dropped => {
                    _ = socket.close(None).await;
                    return;
                }
                Ended::Lost(error) => {
                    // Whoever waits for an answer on the old connection gets
                    // `Disconnected` (their `reply` is dropped).
                    self.pending.clear();
                    _ = self.events.send(Event::ConnectionLost { error });
                }
            }
            match self.reconnect().await {
                Some(new_socket) => socket = new_socket,
                None => return,
            }
            // The server forgot our subscriptions: make them again.
            let streams: Vec<Stream> = self.streams.keys().cloned().collect();
            for stream in streams {
                if self.send_sub(&mut socket, stream, None).await.is_err() {
                    break; // Broke again already; `serve` will notice.
                }
            }
            _ = self.events.send(Event::Reconnected);
        }
    }

    /// Runs one connection until it ends.
    async fn serve(&mut self, socket: &mut Socket) -> Ended {
        let mut last_heard = Instant::now();
        loop {
            // Wait for whichever comes first: something from the server, a
            // command, or too long a silence.
            tokio::select! {
                frame = socket.next() => {
                    last_heard = Instant::now();
                    let text = match frame {
                        None | Some(Ok(Frame::Close(_))) => return Ended::Lost(None),
                        Some(Err(error)) => return Ended::Lost(Some(error.into())),
                        Some(Ok(Frame::Text(text))) => text,
                        // Websocket-level pings are answered by tungstenite itself.
                        Some(Ok(_)) => continue,
                    };
                    if let Err(error) = self.receive(socket, &text).await {
                        return Ended::Lost(Some(error));
                    }
                }
                command = self.commands.recv() => {
                    let Some(command) = command else { return Ended::Dropped };
                    if let Err(error) = self.command(socket, command).await {
                        return Ended::Lost(Some(error));
                    }
                }
                _ = tokio::time::sleep_until(last_heard + SILENCE) => {
                    return Ended::Lost(Some(Error::Timeout));
                }
            }
        }
    }

    /// Handles one message from the server.
    async fn receive(&mut self, socket: &mut Socket, text: &str) -> Result<(), Error> {
        match Incoming::parse(text) {
            Incoming::Ping { id } => {
                socket.send(Frame::text(ddp::pong(id.as_deref()))).await?;
                _ = self.events.send(Event::Ping);
            }
            Incoming::Ready { subs } => {
                for id in subs {
                    if let Some(reply) = self.pending.remove(&id) {
                        _ = reply.send(Ok(Value::Null));
                    }
                }
            }
            Incoming::Nosub { id, error } => {
                // Only a refused subscription has someone waiting; the answer
                // to our own `unsub` doesn't.
                if let Some(reply) = self.pending.remove(&id) {
                    self.streams.retain(|_, sub_id| *sub_id != id);
                    let error = error.unwrap_or_else(|| MethodError {
                        error: Value::from("nosub"),
                        reason: Some("subscription refused".into()),
                        message: None,
                    });
                    _ = reply.send(Err(error.into()));
                }
            }
            Incoming::Changed {
                collection,
                fields: Some(fields),
            } => {
                let event =
                    to_event(&collection, fields).unwrap_or_else(|| Event::Raw(text.to_owned()));
                _ = self.events.send(event);
            }
            // Meteor bookkeeping, e.g. `updated` after a method call, or
            // `added` for the user's own record after login.
            _ => {}
        }
        Ok(())
    }

    /// Carries out one command on a live connection.
    async fn command(&mut self, socket: &mut Socket, command: Command) -> Result<(), Error> {
        match command {
            Command::Subscribe { stream, reply } => {
                if self.streams.contains_key(&stream) {
                    _ = reply.send(Ok(Value::Null));
                    return Ok(());
                }
                self.send_sub(socket, stream, Some(reply)).await?;
            }
            Command::Unsubscribe { stream } => {
                if let Some(id) = self.streams.remove(&stream) {
                    socket.send(Frame::text(ddp::unsub(&id))).await?;
                }
            }
        }
        Ok(())
    }

    /// Sends a `sub` and records it; `reply` (if any) gets the server's answer.
    async fn send_sub(
        &mut self,
        socket: &mut Socket,
        stream: Stream,
        reply: Option<Reply>,
    ) -> Result<(), Error> {
        let id = self.next_id.to_string();
        self.next_id += 1;
        // `false`: Rocket.Chat's "use collection" flag; clients send false.
        let frame = ddp::sub(&id, stream.0, json!([stream.1, false]));
        self.streams.insert(stream, id.clone());
        if let Some(reply) = reply {
            self.pending.insert(id, reply);
        }
        socket.send(Frame::text(frame)).await?;
        Ok(())
    }

    /// Tries until connected again. `None`: stop for good (handles dropped,
    /// or logged out).
    async fn reconnect(&mut self) -> Option<Socket> {
        let mut delay = Duration::from_secs(1);
        loop {
            // Wait before trying, but keep taking commands meanwhile.
            let retry_at = Instant::now() + delay;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(retry_at) => break,
                    command = self.commands.recv() => match command {
                        None => return None,
                        Some(command) => self.command_offline(command),
                    },
                }
            }
            match self.server.open().await {
                Ok((socket, _)) => return Some(socket),
                Err(error) if error.is_logged_out() => {
                    _ = self.events.send(Event::Stopped { error });
                    return None;
                }
                Err(_) => delay = (delay * 2).min(MAX_RETRY_DELAY),
            }
        }
    }

    /// Carries out a command while disconnected: subscriptions are just
    /// recorded, to be made on reconnect.
    fn command_offline(&mut self, command: Command) {
        match command {
            Command::Subscribe { stream, reply } => {
                self.streams.entry(stream).or_default();
                _ = reply.send(Ok(Value::Null));
            }
            Command::Unsubscribe { stream } => {
                self.streams.remove(&stream);
            }
        }
    }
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
            // eventName: "<userId>/notification"; args: [notification].
            if event == "notification" {
                return Notification::from_json(args.next()?).map(Event::Notification);
            }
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
        // eventName: "user-status"; args: [userId, username, code, text],
        // perhaps inside another list.
        "stream-notify-logged" if fields.event_name == "user-status" => {
            Presence::from_event_args(&args.collect::<Vec<_>>()).map(Event::UserStatus)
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
    fn asks_a_proxy_for_a_tunnel() {
        assert_eq!(
            connect_request("chat.example.com:443", None),
            "CONNECT chat.example.com:443 HTTP/1.1\r\nHost: chat.example.com:443\r\n\r\n"
        );
        assert_eq!(
            connect_request(
                "chat.example.com:443",
                Some("Basic QWxhZGRpbjpvcGVuc2VzYW1l")
            ),
            "CONNECT chat.example.com:443 HTTP/1.1\r\nHost: chat.example.com:443\r\n\
             Proxy-Authorization: Basic QWxhZGRpbjpvcGVuc2VzYW1l\r\n\r\n"
        );
    }

    #[test]
    fn reads_whether_the_tunnel_opened() {
        assert_eq!(
            tunnel_opened("HTTP/1.1 200 Connection established\r\n\r\n"),
            Ok(())
        );
        assert_eq!(
            tunnel_opened("HTTP/1.0 200 OK\r\nProxy-Agent: x\r\n\r\n"),
            Ok(())
        );
        assert_eq!(
            tunnel_opened("HTTP/1.1 407 Proxy Authentication Required\r\n\r\n"),
            Err("HTTP/1.1 407 Proxy Authentication Required".to_owned())
        );
        assert!(tunnel_opened("garbage").is_err());
    }

    #[test]
    fn user_status() {
        let args = json!([["u", "alice", 2]]);
        let Some(Event::UserStatus(presence)) = event("stream-notify-logged", "user-status", args)
        else {
            panic!("not a status");
        };
        assert_eq!(presence.username, "alice");
        assert!(event("stream-notify-logged", "roles-change", json!([{}])).is_none());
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
    fn notifications() {
        let notification = json!({ "title": "Alice", "text": "hi", "payload": { "rid": "ROOM" } });
        let Some(Event::Notification(notification)) = event(
            "stream-notify-user",
            "ME/notification",
            json!([notification]),
        ) else {
            panic!("not a notification");
        };
        assert_eq!(notification.room_id, "ROOM");
    }

    #[test]
    fn unknown_events_are_none() {
        assert!(event("stream-notify-user", "ME/notification", json!([{}])).is_none());
        assert!(event("stream-notify-user", "ME/webrtc", json!([{}])).is_none());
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
