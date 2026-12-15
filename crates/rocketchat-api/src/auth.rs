//! Authentication: obtaining credentials, including two-factor (2FA) challenges.
//!
//! Two ways to get [`Credentials`]:
//! - log in with [`LoginRequest`] and take them from the [`LoginResponse`], or
//! - use a personal access token, which already *is* a user ID + token pair.
//!
//! Or first make an account with [`SignUpRequest`], on servers that allow it.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::user::User;

/// What every authenticated request sends, as the `X-User-Id` and `X-Auth-Token` headers.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub user_id: String,
    pub auth_token: String,
}

// Written by hand instead of `#[derive(Debug)]` so the token never ends up in logs.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("user_id", &self.user_id)
            .field("auth_token", &"<redacted>")
            .finish()
    }
}

/// The JSON body of `POST /api/v1/login`.
///
/// No `Debug`, because it can contain a password.
#[derive(Serialize)]
// `untagged`: serialize only the variant's fields, without wrapping them in the variant name.
#[serde(untagged)]
pub enum LoginRequest {
    /// Username (or email) and password. When 2FA is required, the first attempt
    /// fails with a [`TwoFactorChallenge`]; retry with `code` filled in.
    Password {
        user: String,
        password: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// Log in again with an `auth_token` from an earlier login, without a password.
    Resume { resume: String },
}

/// The JSON body of a successful login.
#[derive(Debug, Deserialize)]
pub struct LoginResponse {
    pub data: LoginData,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginData {
    pub user_id: String,
    pub auth_token: String,
    /// The logged-in user.
    pub me: User,
}

impl LoginData {
    pub fn credentials(&self) -> Credentials {
        Credentials {
            user_id: self.user_id.clone(),
            auth_token: self.auth_token.clone(),
        }
    }
}

/// The JSON body of `POST /api/v1/users.register`: a new account.
///
/// What the server allows and requires is in [`crate::server::LoginOptions`].
/// No `Debug`, because it contains a password.
#[derive(Serialize)]
pub struct SignUpRequest {
    pub username: String,
    pub email: String,
    #[serde(rename = "pass")]
    pub password: String,
    /// The display name. May be empty where the server doesn't require one.
    pub name: String,
    /// Why you'd like an account, for the admin who approves new ones
    /// (see [`crate::server::LoginOptions::manual_approval`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The JSON body of a successful sign-up.
#[derive(Debug, Deserialize)]
pub(crate) struct SignUpResponse {
    pub user: SignedUp,
}

/// The account a sign-up made. It can't log in yet if it awaits approval,
/// nor, on servers that require it, before its email address is confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedUp {
    #[serde(rename = "_id")]
    pub id: String,
    pub username: String,
    /// `false` while an admin has yet to approve it.
    #[serde(default = "yes")]
    pub active: bool,
    /// Why it isn't active, e.g. `pending_approval`.
    pub inactive_reason: Option<String>,
}

fn yes() -> bool {
    true
}

/// How a 2FA code is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TwoFactorMethod {
    /// From an authenticator app.
    Totp,
    /// Emailed by the server.
    Email,
    /// The account password, used as a fallback when no other method is set up.
    Password,
    /// A method newer than this library; we can't complete it, but it shouldn't break parsing.
    #[serde(other)]
    Unknown,
}

impl TwoFactorMethod {
    /// The name the server uses, as in the `x-2fa-method` header; `None` for
    /// [`TwoFactorMethod::Unknown`].
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            TwoFactorMethod::Totp => Some("totp"),
            TwoFactorMethod::Email => Some("email"),
            TwoFactorMethod::Password => Some("password"),
            TwoFactorMethod::Unknown => None,
        }
    }
}

/// The second check some changes need once logged in (a new email or
/// password, say): the code the server asked for, by the method it named in
/// its [`TwoFactorChallenge`]. Sent with the request, not in it.
#[derive(Clone, PartialEq, Eq)]
pub struct TwoFactorCode {
    pub method: TwoFactorMethod,
    /// As the server wants it: for [`TwoFactorMethod::Password`], the
    /// password's SHA-256, in hex (see [`TwoFactorCode::password`]).
    pub code: String,
}

impl TwoFactorCode {
    /// A code from an authenticator app or an email.
    pub fn new(method: TwoFactorMethod, code: impl Into<String>) -> Self {
        Self {
            method,
            code: code.into().trim().to_owned(),
        }
    }

    /// The account's password, for servers that ask for it instead of a code
    /// (no 2FA set up).
    pub fn password(password: &str) -> Self {
        use sha2::{Digest as _, Sha256};
        let hash = Sha256::digest(password.as_bytes());
        Self {
            method: TwoFactorMethod::Password,
            code: hash.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }
}

// By hand, so a code or a password's hash never ends up in a log.
impl std::fmt::Debug for TwoFactorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TwoFactorCode")
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

/// The `details` of a `totp-required` error: the server wants a 2FA code before it continues.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TwoFactorChallenge {
    /// The method the code must come from.
    pub method: TwoFactorMethod,
    /// For email: whether the server has already sent the code.
    #[serde(default)]
    pub code_generated: bool,
    /// Every method this user could use instead.
    #[serde(default)]
    pub available_methods: Vec<TwoFactorMethod>,
}

/// The start of setting up 2FA with an authenticator app, from
/// [`crate::Session::start_app_two_factor`]: the app takes `url` (as a QR
/// code) or `secret` (typed in), then shows codes; one of them, given to
/// [`crate::Session::finish_app_two_factor`], turns it on.
#[derive(Clone, PartialEq, Eq)]
pub struct AppTwoFactorSetup {
    /// The shared secret, in base32.
    pub secret: String,
    /// `otpauth://totp/...`: what a QR code for the app holds.
    pub url: String,
}

// Not the secret, even in debug logs.
impl std::fmt::Debug for AppTwoFactorSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AppTwoFactorSetup { .. }")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn password_codes_are_hashed() {
        let code = TwoFactorCode::password("rockchat-test");
        assert_eq!(code.method, TwoFactorMethod::Password);
        // `printf rockchat-test | shasum -a 256`
        assert_eq!(
            code.code,
            "8fd94e98b9711a4e9a84052f2dc44a039b890e90daccc43f76b03b6a6254540e"
        );
        assert!(!format!("{code:?}").contains(&code.code));
    }

    #[test]
    fn parses_login_response() {
        // Shortened from the example in rocketchat-openapi/authentication.yaml.
        let body = json!({
            "status": "success",
            "data": {
                "authToken": "9HqLlyZOugoStsXCUfD_0YdwnNnunAJF8V47U3QHXSq",
                "userId": "aobEdbYhXfu5hkeqG",
                "me": {
                    "_id": "aYjNnig8BEAWeQzMh",
                    "name": "Rocket Cat",
                    "username": "rocket.cat",
                    "status": "offline"
                }
            }
        });

        let response: LoginResponse = serde_json::from_value(body).unwrap();

        assert_eq!(response.data.credentials().user_id, "aobEdbYhXfu5hkeqG");
        assert_eq!(response.data.me.username, "rocket.cat");
        assert_eq!(response.data.me.name.as_deref(), Some("Rocket Cat"));
    }

    #[test]
    fn password_login_omits_missing_code() {
        let request = LoginRequest::Password {
            user: "alice".into(),
            password: "secret".into(),
            code: None,
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({ "user": "alice", "password": "secret" })
        );
    }

    #[test]
    fn resume_login_sends_only_the_token() {
        let request = LoginRequest::Resume {
            resume: "tok".into(),
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({ "resume": "tok" })
        );
    }

    #[test]
    fn parses_two_factor_challenge() {
        // From rocketchat-docs/apidocs/two-factor-authentication-api.md.
        let details = json!({
            "method": "email",
            "codeGenerated": false,
            "codeCount": 1,
            "codeExpires": ["2020-01-02T13:06:42.408Z"],
            "availableMethods": ["email", "webauthn"]
        });

        let challenge: TwoFactorChallenge = serde_json::from_value(details).unwrap();

        assert_eq!(challenge.method, TwoFactorMethod::Email);
        assert!(!challenge.code_generated);
        assert_eq!(
            challenge.available_methods,
            [TwoFactorMethod::Email, TwoFactorMethod::Unknown]
        );
    }

    #[test]
    fn sign_up_sends_pass_and_leaves_out_no_reason() {
        let request = SignUpRequest {
            username: "su1".into(),
            email: "su1@example.com".into(),
            password: "secret".into(),
            name: "Sign Up".into(),
            reason: None,
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({ "username": "su1", "email": "su1@example.com", "pass": "secret", "name": "Sign Up" })
        );
    }

    #[test]
    fn parses_signed_up_awaiting_approval() {
        // From 8.0, with Accounts_ManuallyApproveNewUsers on.
        let body = json!({
            "user": {
                "_id": "xpG7FdJpxtDEk8Gai", "type": "user", "status": "offline",
                "active": false, "inactiveReason": "pending_approval",
                "name": "X", "username": "su5", "__rooms": ["GENERAL"]
            },
            "success": true
        });

        let user = serde_json::from_value::<SignUpResponse>(body).unwrap().user;

        assert!(!user.active);
        assert_eq!(user.inactive_reason.as_deref(), Some("pending_approval"));
        assert_eq!(user.username, "su5");
    }

    #[test]
    fn debug_hides_the_token() {
        let credentials = Credentials {
            user_id: "u1".into(),
            auth_token: "secret-token".into(),
        };

        assert!(!format!("{credentials:?}").contains("secret-token"));
    }
}
