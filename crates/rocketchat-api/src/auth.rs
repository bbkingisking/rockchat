//! Authentication: obtaining credentials, including two-factor (2FA) challenges.
//!
//! Two ways to get [`Credentials`]:
//! - log in with [`LoginRequest`] and take them from the [`LoginResponse`], or
//! - use a personal access token, which already *is* a user ID + token pair.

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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn debug_hides_the_token() {
        let credentials = Credentials {
            user_id: "u1".into(),
            auth_token: "secret-token".into(),
        };

        assert!(!format!("{credentials:?}").contains("secret-token"));
    }
}
