//! The realtime side: DDP over a websocket at `/websocket`, as our library
//! (and the real server) speak it. Each connection is one task that waits
//! for whichever comes first: a message from the client, a change in the
//! world, or time to ping.

use std::collections::HashSet;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message as Frame, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::rest::Shared;
use crate::world::{Change, Dates};

/// The real server pings every 30 seconds.
const PING_EVERY: Duration = Duration::from_secs(30);

pub async fn websocket(upgrade: WebSocketUpgrade, State(world): State<Shared>) -> Response {
    upgrade.on_upgrade(|socket| connection(socket, world))
}

/// One client's connection, from handshake to close.
async fn connection(mut socket: WebSocket, world: Shared) {
    let mut changes = world.lock().unwrap().changes.subscribe();
    let mut logged_in = false;
    // What this client subscribed to: (stream, event name), and the sub IDs.
    let mut streams: HashSet<(String, String)> = HashSet::new();
    let mut ids: Vec<(String, (String, String))> = Vec::new();
    // After `silence`, this connection says nothing until the client gives up.
    let mut silent = false;
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    println!("websocket: connected");

    loop {
        let reply = tokio::select! {
            frame = socket.recv() => {
                let text = match frame {
                    Some(Ok(Frame::Text(text))) => text,
                    Some(Ok(Frame::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => continue,
                };
                if silent {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
                answer(&message, &world, &mut logged_in, &mut streams, &mut ids)
            }
            change = changes.recv() => match change {
                Ok(Change::Event { collection, event_name, args }) => {
                    let wanted = streams.contains(&(collection.to_owned(), event_name.clone()));
                    if !wanted || silent {
                        continue;
                    }
                    vec![json!({
                        "msg": "changed",
                        "collection": collection,
                        "id": "id",
                        "fields": { "eventName": event_name, "args": args },
                    })]
                }
                Ok(Change::Drop) => break,
                Ok(Change::Silence) => {
                    silent = true;
                    continue;
                }
                // Fell behind: some changes were missed. Carry on.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            },
            _ = ping.tick() => {
                if silent {
                    continue;
                }
                vec![json!({ "msg": "ping" })]
            }
        };
        for frame in reply {
            if socket
                .send(Frame::Text(frame.to_string().into()))
                .await
                .is_err()
            {
                println!("websocket: closed");
                return;
            }
        }
    }
    _ = socket.send(Frame::Close(None)).await;
    println!("websocket: closed");
}

/// What to send back for one client message.
fn answer(
    message: &Value,
    world: &Shared,
    logged_in: &mut bool,
    streams: &mut HashSet<(String, String)>,
    ids: &mut Vec<(String, (String, String))>,
) -> Vec<Value> {
    let id = message["id"].clone();
    match message["msg"].as_str() {
        Some("connect") => vec![json!({ "msg": "connected", "session": "dummy-session" })],
        Some("ping") => match id {
            Value::Null => vec![json!({ "msg": "pong" })],
            id => vec![json!({ "msg": "pong", "id": id })],
        },
        Some("method") if message["method"] == "login" => {
            let world = world.lock().unwrap();
            let token = message["params"][0]["resume"].as_str().unwrap_or_default();
            if !world.token_works(token) {
                // What the real server said to a made-up token.
                let error = json!({
                    "error": 401, "reason": "User not found",
                    "message": "User not found [401]", "errorType": "Meteor.Error",
                });
                return vec![json!({ "msg": "result", "id": id, "error": error })];
            }
            *logged_in = true;
            let expires = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24 * 90);
            let result = json!({
                "id": world.me().id, "token": token,
                "tokenExpires": Dates::Ejson.of(expires), "type": "resume",
            });
            // Meteor's bookkeeping follows a method call; clients ignore it.
            vec![
                json!({ "msg": "result", "id": id, "result": result }),
                json!({ "msg": "updated", "methods": [id] }),
            ]
        }
        Some("method") => {
            let name = message["method"].as_str().unwrap_or_default();
            let error = json!({
                "error": 404, "reason": format!("Method '{name}' not found"),
                "message": format!("Method '{name}' not found [404]"), "errorType": "Meteor.Error",
            });
            vec![json!({ "msg": "result", "id": id, "error": error })]
        }
        Some("sub") => {
            let stream = message["name"].as_str().unwrap_or_default().to_owned();
            let event = message["params"][0].as_str().unwrap_or_default().to_owned();
            if !*logged_in || !allowed(world, &stream, &event) {
                let error = json!({
                    "error": "not-allowed", "reason": "Not allowed",
                    "message": "Not allowed [not-allowed]", "errorType": "Meteor.Error",
                });
                return vec![json!({ "msg": "nosub", "id": id, "error": error })];
            }
            let key = (stream, event);
            streams.insert(key.clone());
            ids.push((id.as_str().unwrap_or_default().to_owned(), key));
            vec![json!({ "msg": "ready", "subs": [id] })]
        }
        Some("unsub") => {
            let sub_id = id.as_str().unwrap_or_default();
            if let Some(at) = ids.iter().position(|(i, _)| i == sub_id) {
                let (_, key) = ids.remove(at);
                streams.remove(&key);
            }
            vec![json!({ "msg": "nosub", "id": id })]
        }
        _ => Vec::new(),
    }
}

/// Whether the logged-in user may subscribe to this stream event.
fn allowed(world: &Shared, stream: &str, event: &str) -> bool {
    let world = world.lock().unwrap();
    let me = &world.me().id;
    let member = |room_id: &str| world.memberships.contains_key(room_id);
    match stream {
        "stream-room-messages" => member(event),
        "stream-notify-room" => event.strip_suffix("/deleteMessage").is_some_and(member),
        "stream-notify-user" => {
            event == format!("{me}/subscriptions-changed")
                || event == format!("{me}/rooms-changed")
                || event == format!("{me}/notification")
        }
        "stream-notify-logged" => event == "user-status",
        _ => false,
    }
}
