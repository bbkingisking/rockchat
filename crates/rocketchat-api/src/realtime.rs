//! The realtime connection: a websocket the server pushes events through.
//!
//! [`Realtime::connect`] opens it and logs in with a [`Session`]'s token. A
//! background task then owns the socket: it answers the server's pings,
//! hands method results to whoever is waiting for them, and passes everything
//! else on as [`Event`]s, which the caller reads with [`Realtime::next_event`].
//!
//! ```text
//!  caller ──call()──► commands ──► ┌─────────────────┐ ◄──► websocket
//!  caller ◄─next_event()── events ◄┤ background task │
//!                                  └─────────────────┘
//! ```

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use rustls_platform_verifier::BuilderVerifierExt as _;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use crate::Session;
use crate::ddp::{self, Incoming, MethodError};
use crate::error::Error;

/// How long to wait for the handshake or a method's answer.
const TIMEOUT: Duration = Duration::from_secs(30);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Something the server pushed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A message this library doesn't interpret yet, as received. For
    /// debugging; real events (new messages, room changes) come later.
    Raw(String),
    /// The server pinged and was answered. Shows the connection is alive.
    Ping,
    /// The connection is gone; this is the last event. `error` says why, if
    /// it didn't close normally.
    Disconnected { error: Option<Error> },
}

/// An open, logged-in realtime connection. Dropping it closes the connection.
pub struct Realtime {
    commands: mpsc::UnboundedSender<Command>,
    events: mpsc::UnboundedReceiver<Event>,
    next_id: AtomicU64,
    user_id: String,
}

/// What the caller asks the background task to do.
enum Command {
    Call {
        id: String,
        frame: String,
        reply: oneshot::Sender<Result<Value, MethodError>>,
    },
}

impl Realtime {
    /// Connects to the session's server and logs in with its token.
    ///
    /// Must be called within a tokio runtime: the connection runs on a task.
    pub async fn connect(session: &Session) -> Result<Realtime, Error> {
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

        let mut realtime = Realtime {
            commands,
            events,
            next_id: AtomicU64::new(1),
            user_id: String::new(),
        };
        let token = &session.credentials().auth_token;
        let result = realtime.call("login", json!([{ "resume": token }])).await?;
        realtime.user_id = result["id"]
            .as_str()
            .ok_or_else(|| Error::Protocol(format!("login result without an id: {result}")))?
            .to_owned();
        Ok(realtime)
    }

    /// The logged-in user's ID, as the server confirmed it.
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// The next event, waiting for one if need be. `None` once the
    /// connection is gone and every event has been read.
    ///
    /// Keep reading: events queue up until they're read.
    pub async fn next_event(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Calls a server method and waits for its result.
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let (reply, answer) = oneshot::channel();
        let frame = ddp::method(&id, method, params);
        self.commands
            .send(Command::Call { id, frame, reply })
            .map_err(|_| Error::Disconnected)?;

        match tokio::time::timeout(TIMEOUT, answer).await {
            Err(_) => Err(Error::Timeout),
            // The task dropped `reply`: the connection closed first.
            Ok(Err(_)) => Err(Error::Disconnected),
            Ok(Ok(result)) => Ok(result?),
        }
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

/// The background task: owns the socket until it closes or `Realtime` is dropped.
async fn run(
    mut socket: Socket,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
) {
    // Method calls waiting for their result, by id.
    let mut pending: HashMap<String, oneshot::Sender<Result<Value, MethodError>>> = HashMap::new();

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
                    _ => _ = events.send(Event::Raw(text.to_string())),
                }
            }
            command = commands.recv() => match command {
                // `Realtime` was dropped: say goodbye and stop.
                None => {
                    _ = socket.close(None).await;
                    return;
                }
                Some(Command::Call { id, frame, reply }) => {
                    if let Err(error) = socket.send(Frame::text(frame)).await {
                        break Some(error.into());
                    }
                    pending.insert(id, reply);
                }
            },
        }
    };

    // Dropping `pending` tells every waiting caller the connection closed.
    _ = events.send(Event::Disconnected { error });
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
