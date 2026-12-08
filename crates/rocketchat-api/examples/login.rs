//! Probe: exercise the library's auth against a real Rocket.Chat server.
//!
//! 1. Log in with password + 2FA, and fetch the user with the new session.
//! 2. Log in again with `Resume` and the token from step 1, as an app does on launch.
//! 3. Log out, then check that the tokens no longer work.
//!
//! Run from the workspace root:
//!     cargo run -p rocketchat-api --example login
//!
//! Set RC_URL (e.g. https://chat.example.com) to skip the server prompt.
//! The password and auth tokens are never printed.

use std::io::{self, Write};

use rocketchat_api::auth::{LoginData, LoginRequest};
use rocketchat_api::error::ApiErrorKind;
use rocketchat_api::{Client, Error};

// Starts a tokio runtime and runs `main` on it: the library needs one.
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = match std::env::var("RC_URL") {
        Ok(url) => url,
        Err(_) => prompt("Server URL")?,
    };
    let user = prompt("Username or email")?;
    let password = rpassword::prompt_password("Password: ")?;
    let client = Client::new(server)?;

    // 1. Password + 2FA.
    let Some(first) = password_login(&client, &user, &password).await? else {
        return Ok(());
    };
    println!("\n1. Password login OK: {:?}", first.credentials());
    let session = client.session(first.credentials());
    println!("   GET /api/v1/me → @{}", session.me().await?.username);

    // 2. Resume with that token: no password, no 2FA.
    let request = LoginRequest::Resume {
        resume: first.auth_token.clone(),
    };
    let resumed = match client.login(&request).await {
        Ok(resumed) => resumed,
        Err(error) => {
            println!("\n2. Resume login failed: {}", describe(&error));
            session.logout().await?;
            return Ok(());
        }
    };
    // Compared, never printed.
    let same_token = resumed.auth_token == first.auth_token;
    println!("\n2. Resume login OK. Same token as step 1: {same_token}");
    let resumed_session = client.session(resumed.credentials());
    println!(
        "   GET /api/v1/me → @{}",
        resumed_session.me().await?.username
    );

    // 3. Log out every token we got, then check that none of them works any more.
    resumed_session.logout().await?;
    if !same_token {
        session.logout().await?;
    }
    println!("\n3. Logged out.");
    for (name, login) in [("step 1", &first), ("step 2", &resumed)] {
        let result = client.session(login.credentials()).me().await;
        let outcome = match result {
            Ok(_) => "!! still works".to_owned(),
            Err(error) => describe(&error),
        };
        println!("   GET /api/v1/me with the {name} token → {outcome}");
    }
    Ok(())
}

/// Logs in with a password, asking for 2FA codes until one works.
/// Returns `None` (after printing why) if the login fails for another reason.
async fn password_login(
    client: &Client,
    user: &str,
    password: &str,
) -> io::Result<Option<LoginData>> {
    let mut code = None;
    loop {
        let request = LoginRequest::Password {
            user: user.to_owned(),
            password: password.to_owned(),
            code: code.take(),
        };
        match client.login(&request).await {
            Ok(login) => return Ok(Some(login)),
            // The server wants a 2FA code (first time, or again after a wrong one).
            Err(Error::Api(error)) => match error.kind() {
                ApiErrorKind::TwoFactorRequired(challenge)
                | ApiErrorKind::TwoFactorInvalid(challenge) => {
                    println!("\n{error}");
                    code = Some(prompt(&format!("2FA code ({:?})", challenge.method))?);
                }
                _ => {
                    println!("\nLogin failed: {}", describe(&Error::Api(error)));
                    return Ok(None);
                }
            },
            Err(error) => {
                println!("\nLogin failed: {}", describe(&error));
                return Ok(None);
            }
        }
    }
}

/// One line for an error, with the `ApiErrorKind` when the server sent one.
fn describe(error: &Error) -> String {
    match error {
        Error::Api(api) => format!("{api} → {:?}", api.kind()),
        other => other.to_string(),
    }
}

fn prompt(label: &str) -> io::Result<String> {
    print!("{label}: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}
