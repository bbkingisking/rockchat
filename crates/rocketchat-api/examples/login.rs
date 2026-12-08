//! Probe: log in to a real Rocket.Chat server with our auth types and print exactly
//! what the server answers, so we can see the real response shapes (including 2FA).
//!
//! Run from the workspace root:
//!     cargo run -p rocketchat-api --example login
//!
//! Set RC_URL (e.g. https://chat.example.com) to skip the server prompt.
//! Auth tokens are blanked out before anything is printed; the password is never printed.

use std::io::{self, Write};

use rocketchat_api::auth::{LoginRequest, LoginResponse, TwoFactorChallenge};
use rocketchat_api::error::{ApiError, ApiErrorKind};
use serde_json::Value;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = match std::env::var("RC_URL") {
        Ok(url) => url,
        Err(_) => prompt("Server URL")?,
    };
    let url = format!("{}/api/v1/login", server.trim_end_matches('/'));
    let user = prompt("Username or email")?;
    let password = rpassword::prompt_password("Password: ")?;

    // Report 4xx/5xx as ordinary responses instead of errors: we want to see their bodies.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();

    // First attempt, without a 2FA code.
    let request = LoginRequest::Password {
        user: user.clone(),
        password: password.clone(),
        code: None,
    };
    let mut body = send(&agent, &url, &request)?;

    // While the server wants a 2FA code (first time, or again after a wrong one), ask and retry.
    while let Some(challenge) = two_factor_challenge(&body) {
        let code = prompt(&format!("\n2FA code ({:?})", challenge.method))?;
        let request = LoginRequest::Password {
            user: user.clone(),
            password: password.clone(),
            code: Some(code),
        };
        body = send(&agent, &url, &request)?;
    }

    // Whatever the outcome, try our success type on the final answer.
    match serde_json::from_value::<LoginResponse>(body) {
        Ok(login) => {
            println!(
                "\nParsed as LoginResponse. Logged in as: {:#?}",
                login.data.me
            );
            println!("Credentials: {:?}", login.data.credentials());
        }
        Err(error) => println!("\nNot a LoginResponse ({error})."),
    }
    Ok(())
}

/// If `body` is an error, prints how our `ApiError` reads it; returns the 2FA challenge if any.
fn two_factor_challenge(body: &Value) -> Option<TwoFactorChallenge> {
    let error: ApiError = serde_json::from_value(body.clone()).ok()?;
    println!("\nParsed as ApiError: {error} → {:?}", error.kind());
    match error.kind() {
        ApiErrorKind::TwoFactorRequired(challenge) | ApiErrorKind::TwoFactorInvalid(challenge) => {
            Some(challenge)
        }
        _ => None,
    }
}

/// POSTs the request as JSON, prints the status and (token-redacted) body, and returns the body.
fn send(
    agent: &ureq::Agent,
    url: &str,
    request: &LoginRequest,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut response = agent.post(url).send_json(request)?;
    let text = response.body_mut().read_to_string()?;
    // Not every error page is JSON; keep it as plain text then.
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));

    // Print a redacted copy; return the original so parsing still sees the real token.
    let mut shown = body.clone();
    redact(&mut shown);
    println!(
        "\n← HTTP {}\n{}",
        response.status(),
        serde_json::to_string_pretty(&shown)?
    );
    Ok(body)
}

/// Blanks out every token field, at any depth.
fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if key.to_lowercase().contains("token") {
                    *value = Value::String("<redacted>".into());
                } else {
                    redact(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        _ => {}
    }
}

fn prompt(label: &str) -> io::Result<String> {
    print!("{label}: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}
