//! DDP, the protocol on Rocket.Chat's realtime websocket (from Meteor, the
//! framework Rocket.Chat is built on). Plain message types, no networking:
//! [`crate::realtime`] does the talking.
//!
//! Every message is a JSON object with a `msg` field saying what it is:
//! - `connect` → `connected` (or `failed`): the handshake;
//! - `method` → `result`: a request and its answer, matched by `id`;
//! - `ping` → `pong`: keep-alive, both ways;
//! - `sub` → `ready` (or `nosub` if refused), then `changed` for each event;
//!   `unsub` → `nosub`: subscriptions to event streams.

use serde::Deserialize;
use serde_json::{Value, json};

/// A message from the server, as far as this library understands it.
#[derive(Debug, Deserialize)]
#[serde(tag = "msg", rename_all = "lowercase")]
pub(crate) enum Incoming {
    Connected,
    /// The server doesn't speak our DDP version.
    Failed {
        version: Option<String>,
    },
    Ping {
        id: Option<String>,
    },
    /// The answer to a method call.
    Result {
        id: String,
        #[serde(default)]
        result: Value,
        error: Option<MethodError>,
    },
    /// Subscriptions that are now active, by id.
    Ready {
        subs: Vec<String>,
    },
    /// A subscription ended: refused (with `error`), or after our `unsub`.
    Nosub {
        id: String,
        error: Option<MethodError>,
    },
    /// An event on a stream we subscribed to.
    Changed {
        collection: String,
        fields: Option<Fields>,
    },
    /// Anything else, including frames with no `msg` at all (e.g. `{"server_id":"0"}`).
    #[serde(other)]
    Other,
}

/// What a `changed` carries, for Rocket.Chat's `stream-*` collections.
#[derive(Debug, Deserialize)]
pub(crate) struct Fields {
    /// Which event: a room ID, or e.g. `"<userId>/subscriptions-changed"`.
    #[serde(rename = "eventName")]
    pub event_name: String,
    #[serde(default)]
    pub args: Vec<Value>,
}

impl Incoming {
    pub fn parse(text: &str) -> Incoming {
        serde_json::from_str(text).unwrap_or(Incoming::Other)
    }
}

/// The first message: which DDP version we speak.
pub(crate) fn connect() -> String {
    json!({ "msg": "connect", "version": "1", "support": ["1"] }).to_string()
}

/// The answer to a `ping`, echoing its `id` if it had one.
pub(crate) fn pong(id: Option<&str>) -> String {
    match id {
        Some(id) => json!({ "msg": "pong", "id": id }),
        None => json!({ "msg": "pong" }),
    }
    .to_string()
}

/// Calls a server method, e.g. `login`. The answer is a `result` with the same `id`.
pub(crate) fn method(id: &str, method: &str, params: Value) -> String {
    json!({ "msg": "method", "id": id, "method": method, "params": params }).to_string()
}

/// Subscribes to a stream, e.g. `stream-room-messages` with `[roomId, false]`.
/// The answer is a `ready` listing this `id`, or a `nosub` with an error.
pub(crate) fn sub(id: &str, name: &str, params: Value) -> String {
    json!({ "msg": "sub", "id": id, "name": name, "params": params }).to_string()
}

/// Ends the subscription with this `id`.
pub(crate) fn unsub(id: &str) -> String {
    json!({ "msg": "unsub", "id": id }).to_string()
}

/// A realtime method call failed on the server. The documented example:
///
/// ```json
/// { "error": 403, "reason": "Incorrect password",
///   "message": "Incorrect password [403]", "errorType": "Meteor.Error" }
/// ```
#[derive(Debug, Clone, PartialEq, Deserialize, thiserror::Error)]
#[error("{}", self.message.as_deref().or(self.reason.as_deref()).unwrap_or("method call failed"))]
pub struct MethodError {
    /// A code: an HTTP-like number (`403`) or a string (`"too-many-requests"`).
    pub error: Value,
    /// The human-readable part.
    pub reason: Option<String>,
    /// `reason` with the code appended, e.g. "... [403]".
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_the_server_sends() {
        assert!(matches!(
            Incoming::parse(r#"{"msg":"connected","session":"abc"}"#),
            Incoming::Connected
        ));
        assert!(matches!(
            Incoming::parse(r#"{"msg":"ping"}"#),
            Incoming::Ping { id: None }
        ));
        assert!(matches!(
            Incoming::parse(r#"{"server_id":"0"}"#),
            Incoming::Other
        ));
        assert!(matches!(
            Incoming::parse(r#"{"msg":"updated","methods":["1"]}"#),
            Incoming::Other
        ));
    }

    #[test]
    fn parses_subscription_messages() {
        let Incoming::Ready { subs } = Incoming::parse(r#"{"msg":"ready","subs":["89494"]}"#)
        else {
            panic!("not ready");
        };
        assert_eq!(subs, ["89494"]);

        let Incoming::Changed { collection, fields } = Incoming::parse(
            r#"{"msg":"changed","collection":"stream-room-messages","id":"id",
                "fields":{"eventName":"ROOM","args":[{"_id":"m"}]}}"#,
        ) else {
            panic!("not changed");
        };
        let fields = fields.unwrap();
        assert_eq!(collection, "stream-room-messages");
        assert_eq!(fields.event_name, "ROOM");
        assert_eq!(fields.args.len(), 1);

        // A plain unsubscribe acknowledgement has no error.
        assert!(matches!(
            Incoming::parse(r#"{"msg":"nosub","id":"7"}"#),
            Incoming::Nosub { error: None, .. }
        ));
    }

    #[test]
    fn parses_results() {
        // From rocketchat-docs/apidocs/login-realtime.md.
        let Incoming::Result { id, result, error } = Incoming::parse(
            r#"{"msg":"result","id":"42","result":{"id":"3Dw26TXWxvi8gwfgM","token":"72kB",
                "tokenExpires":{"$date":1696417505309},"type":"password"}}"#,
        ) else {
            panic!("not a result");
        };
        assert_eq!(id, "42");
        assert_eq!(result["id"], "3Dw26TXWxvi8gwfgM");
        assert_eq!(error, None);

        let Incoming::Result { error, .. } = Incoming::parse(
            r#"{"msg":"result","id":"42","error":{"error":403,"reason":"Incorrect password",
                "message":"Incorrect password [403]","errorType":"Meteor.Error"}}"#,
        ) else {
            panic!("not a result");
        };
        assert_eq!(error.unwrap().to_string(), "Incorrect password [403]");
    }

    #[test]
    fn pong_echoes_the_id() {
        // Compared as JSON values: key order in the text depends on serde_json's features.
        let parse = |text: String| serde_json::from_str::<Value>(&text).unwrap();
        assert_eq!(parse(pong(None)), json!({ "msg": "pong" }));
        assert_eq!(parse(pong(Some("7"))), json!({ "msg": "pong", "id": "7" }));
    }
}
