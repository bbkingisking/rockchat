//! Errors: [`Error`] for anything a library call can fail with, [`ApiError`] for
//! errors the Rocket.Chat server itself reports.

use serde::Deserialize;
use serde_json::Value;

use crate::auth::TwoFactorChallenge;
use crate::ddp::MethodError;
use crate::room::RoomKind;

/// Everything a call to the server can fail with.
///
/// `non_exhaustive`: new kinds of failure may be added, so a `match` on this
/// outside the library needs a `_` arm.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The server answered with an error. Check [`ApiError::kind`], e.g. for 2FA.
    // `transparent`: print exactly like the inner ApiError.
    // Boxed: an ApiError is big, and every `Result` would carry its size.
    #[error(transparent)]
    Api(Box<ApiError>),

    /// The request never got a proper answer: no network, DNS, TLS, timeout, invalid URL...
    // The cause, not reqwest's own text: that's only "error sending request
    // for url (...)", with the whole address.
    #[error("could not reach the server: {}", cause(.0))]
    Http(#[from] reqwest::Error),

    /// The server answered, but not with the JSON we expected (e.g. an HTML error page).
    #[error("unexpected response from the server (HTTP {status}): {source}")]
    UnexpectedResponse {
        status: u16,
        source: serde_json::Error,
    },

    /// The realtime websocket failed: couldn't connect, or the connection broke.
    #[error("realtime connection failed: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),

    /// The system's proxy, which the realtime websocket goes through,
    /// couldn't be used: it refused the tunnel, or it's a kind this library
    /// can't use (only `http://` proxies).
    #[error("the proxy {0}")]
    Proxy(String),

    /// The realtime connection is closed, or closed before an answer came.
    #[error("the realtime connection is closed")]
    Disconnected,

    /// A realtime method call failed on the server.
    #[error(transparent)]
    Method(#[from] MethodError),

    /// The server didn't answer in time.
    #[error("the server didn't answer in time")]
    Timeout,

    /// The server broke the realtime protocol, e.g. an odd handshake.
    #[error("unexpected realtime message: {0}")]
    Protocol(String),

    /// A URL that isn't on this server: downloading it would send the login
    /// elsewhere, so it's refused.
    #[error("not a URL on this server: {0}")]
    ForeignUrl(String),

    /// [`crate::user::UserStatus::Unknown`] can't be set: it isn't a status.
    #[error("can't set an unknown status")]
    UnknownStatus,

    /// This library can't do that for this kind of room, e.g. fetch the
    /// history of a livechat room, which uses a different API.
    #[error("not supported for {0:?} rooms")]
    UnsupportedRoomKind(RoomKind),
}

/// What's at the bottom of a failed request, e.g. "Connection refused (os
/// error 61)"; never its address, which can be very long.
fn cause(error: &reqwest::Error) -> String {
    let mut deepest: &dyn std::error::Error = error;
    while let Some(source) = deepest.source() {
        deepest = source;
    }
    let text = deepest.to_string();
    match error.url() {
        Some(url) => text.replace(&format!(" for url ({url})"), ""),
        None => text,
    }
}

// Lets `?` turn an ApiError into an Error automatically.
impl From<ApiError> for Error {
    fn from(error: ApiError) -> Self {
        Error::Api(Box::new(error))
    }
}

impl Error {
    /// The session's token no longer works (logged out, expired, revoked):
    /// the user has to log in again. Recognizes both REST's and realtime's way
    /// of saying so.
    pub fn is_logged_out(&self) -> bool {
        match self {
            Error::Api(api) => api.kind() == ApiErrorKind::SessionInvalid,
            // Seen on realtime login with a bad token: 401 "User not found".
            Error::Method(method) => method.error == 401,
            _ => false,
        }
    }
}

/// The error body every REST endpoint returns, observed as:
///
/// ```json
/// { "status": "error", "success": false, "error": "totp-required",
///   "message": "TOTP Required", "details": { ... } }
/// ```
#[derive(Debug, Clone, PartialEq, Deserialize, thiserror::Error)]
// What the error prints as (its `Display`), e.g. "TOTP Required [totp-required]".
#[error("{message} [{error}]")]
pub struct ApiError {
    /// Machine-readable code, e.g. `totp-required` or `Unauthorized`.
    pub error: String,
    /// Human-readable text.
    #[serde(default)]
    pub message: String,
    /// Extra data some errors carry, such as the 2FA challenge.
    pub details: Option<Value>,
    /// Machine-readable code where `error` is a sentence, e.g. `error` "User
    /// registration is disabled [error-user-registration-disabled]" comes with
    /// `errorType` `error-user-registration-disabled`. Use [`ApiError::code`].
    #[serde(rename = "errorType")]
    pub error_type: Option<String>,
}

/// What an [`ApiError`] means for the caller, for the errors we handle specially.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiErrorKind {
    /// The request needs a 2FA code: retry it with one.
    TwoFactorRequired(TwoFactorChallenge),
    /// The 2FA code was wrong: retry with another. The server repeats the challenge.
    TwoFactorInvalid(TwoFactorChallenge),
    /// Wrong username or password, or an unknown user: the server deliberately doesn't say which.
    Unauthorized,
    /// The session's credentials are no longer valid (logged out, expired, revoked):
    /// log in again.
    SessionInvalid,
    /// Anything else; see `error` and `message`.
    Other,
}

/// The server has no short code for an invalid session, only this sentence in `error`.
/// Fragile (a server update could reword it), but it's all there is.
const SESSION_INVALID: &str = "You must be logged in to do this.";

impl ApiError {
    /// The error's machine-readable code: `errorType` when the server sends
    /// one, else `error`, which some errors use for the code (`error-invalid-email`)
    /// and others for a sentence ("Email already exists", which has no code).
    pub fn code(&self) -> &str {
        self.error_type.as_deref().unwrap_or(&self.error)
    }

    pub fn kind(&self) -> ApiErrorKind {
        // The 2FA ones by their code: logging in sends it in `error`, other
        // endpoints in `errorType`, with a sentence in `error`.
        match (self.code(), self.two_factor_challenge()) {
            ("totp-required", Some(challenge)) => {
                return ApiErrorKind::TwoFactorRequired(challenge);
            }
            ("totp-invalid", Some(challenge)) => return ApiErrorKind::TwoFactorInvalid(challenge),
            _ => {}
        }
        match (self.error.as_str(), self.two_factor_challenge()) {
            ("totp-required", Some(challenge)) => ApiErrorKind::TwoFactorRequired(challenge),
            ("totp-invalid", Some(challenge)) => ApiErrorKind::TwoFactorInvalid(challenge),
            ("Unauthorized", _) => ApiErrorKind::Unauthorized,
            (SESSION_INVALID, _) => ApiErrorKind::SessionInvalid,
            _ => ApiErrorKind::Other,
        }
    }

    fn two_factor_challenge(&self) -> Option<TwoFactorChallenge> {
        serde_json::from_value(self.details.clone()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::TwoFactorMethod;
    use serde_json::json;

    #[tokio::test]
    async fn unreachable_says_why_without_the_address() {
        // A port nobody listens on: taken, then let go.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}/api/v1/settings.public?_id=Long");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = Error::from(client.get(url).send().await.unwrap_err());
        let text = error.to_string();
        assert!(text.starts_with("could not reach the server: "), "{text}");
        assert!(!text.contains("settings.public"), "{text}");
        assert!(!text.contains("error sending request"), "{text}");
    }

    #[test]
    fn two_factor_outside_login() {
        // users.updateOwnBasicInfo on 8.9, changing the email.
        let body = json!({
            "success": false,
            "error": "TOTP Required [totp-required]",
            "errorType": "totp-required",
            "details": {"method": "password", "codeGenerated": false, "availableMethods": []},
        });
        let error: ApiError = serde_json::from_value(body).unwrap();
        let ApiErrorKind::TwoFactorRequired(challenge) = error.kind() else {
            panic!("not a 2FA challenge: {:?}", error.kind());
        };
        assert_eq!(challenge.method, TwoFactorMethod::Password);
    }

    // The response bodies below are copied from a real server (see examples/login.rs).

    fn totp_challenge() -> TwoFactorChallenge {
        TwoFactorChallenge {
            method: TwoFactorMethod::Totp,
            code_generated: false,
            available_methods: vec![TwoFactorMethod::Totp],
        }
    }

    fn parse(body: Value) -> ApiError {
        serde_json::from_value(body).unwrap()
    }

    #[test]
    fn two_factor_required() {
        let error = parse(json!({
            "details": { "availableMethods": ["totp"], "codeGenerated": false, "method": "totp" },
            "error": "totp-required",
            "message": "TOTP Required",
            "status": "error",
            "success": false
        }));

        assert_eq!(
            error.kind(),
            ApiErrorKind::TwoFactorRequired(totp_challenge())
        );
        assert_eq!(error.to_string(), "TOTP Required [totp-required]");
    }

    #[test]
    fn two_factor_invalid() {
        let error = parse(json!({
            "details": { "availableMethods": ["totp"], "codeGenerated": false, "method": "totp" },
            "error": "totp-invalid",
            "message": "TOTP Invalid",
            "status": "error",
            "success": false
        }));

        assert_eq!(
            error.kind(),
            ApiErrorKind::TwoFactorInvalid(totp_challenge())
        );
    }

    #[test]
    fn unauthorized() {
        // Same body for a wrong password and for a user that doesn't exist.
        let error = parse(json!({
            "error": "Unauthorized",
            "message": "Unauthorized",
            "status": "error",
            "success": false
        }));

        assert_eq!(error.kind(), ApiErrorKind::Unauthorized);
        assert_eq!(error.details, None);
    }

    #[test]
    fn session_invalid() {
        // A request with the credentials of a logged-out session.
        let error = parse(json!({
            "error": "You must be logged in to do this.",
            "message": "You must be logged in to do this."
        }));

        assert_eq!(error.kind(), ApiErrorKind::SessionInvalid);
        assert!(Error::from(error).is_logged_out());
    }

    #[test]
    fn realtime_logged_out() {
        // What the probe got for realtime login with a made-up token.
        let refused: MethodError = serde_json::from_value(json!({
            "error": 401,
            "reason": "User not found",
            "message": "User not found [401]",
            "errorType": "Meteor.Error"
        }))
        .unwrap();

        assert!(Error::Method(refused).is_logged_out());
        assert!(!Error::Timeout.is_logged_out());
    }

    #[test]
    fn code_prefers_error_type() {
        // What 8.0 sends for a sign-up on a server that doesn't allow them.
        let disabled = parse(json!({
            "success": false,
            "error": "User registration is disabled [error-user-registration-disabled]",
            "errorType": "error-user-registration-disabled",
            "details": { "method": "registerUser" }
        }));
        // And for a login before the email address is confirmed: the code in `error`.
        let unconfirmed = parse(json!({
            "success": false,
            "error": "error-invalid-email",
            "status": "error",
            "message": "Invalid email __email__"
        }));

        assert_eq!(disabled.code(), "error-user-registration-disabled");
        assert_eq!(unconfirmed.code(), "error-invalid-email");
    }

    #[test]
    fn unknown_error_is_other() {
        let error = parse(json!({ "error": "error-something-new", "success": false }));

        assert_eq!(error.kind(), ApiErrorKind::Other);
        assert_eq!(error.message, "");
    }
}
