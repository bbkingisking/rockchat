//! Errors reported by the Rocket.Chat server.

use serde::Deserialize;
use serde_json::Value;

use crate::auth::TwoFactorChallenge;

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
    /// Anything else; see `error` and `message`.
    Other,
}

impl ApiError {
    pub fn kind(&self) -> ApiErrorKind {
        match (self.error.as_str(), self.two_factor_challenge()) {
            ("totp-required", Some(challenge)) => ApiErrorKind::TwoFactorRequired(challenge),
            ("totp-invalid", Some(challenge)) => ApiErrorKind::TwoFactorInvalid(challenge),
            ("Unauthorized", _) => ApiErrorKind::Unauthorized,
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
    fn unknown_error_is_other() {
        let error = parse(json!({ "error": "error-something-new", "success": false }));

        assert_eq!(error.kind(), ApiErrorKind::Other);
        assert_eq!(error.message, "");
    }
}
