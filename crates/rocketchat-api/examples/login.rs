//! Probe: log in to a real Rocket.Chat server through the library's `Client`,
//! answering 2FA challenges, then fetch the user with the new session and log out.
//!
//! Run from the workspace root:
//!     cargo run -p rocketchat-api --example login
//!
//! Set RC_URL (e.g. https://chat.example.com) to skip the server prompt.
//! The password and auth token are never printed.

use std::io::{self, Write};

use rocketchat_api::auth::LoginRequest;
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

    let mut code = None;
    loop {
        let request = LoginRequest::Password {
            user: user.clone(),
            password: password.clone(),
            code: code.take(),
        };

        match client.login(&request).await {
            Ok(login) => {
                println!("\nLogged in. Credentials: {:?}", login.credentials());

                // From here on, requests carry the credentials.
                let session = client.session(login.credentials());
                println!("GET /api/v1/me → {:#?}", session.me().await?);

                // Clean up: invalidate the token, so the probe leaves no session behind.
                session.logout().await?;
                println!("Logged out.");

                // Prove it: the old credentials must no longer work.
                let stale = client.session(login.credentials());
                match stale.me().await {
                    Ok(_) => println!("!! Old credentials still work: logout did nothing."),
                    Err(Error::Api(error)) => {
                        println!("GET /api/v1/me with old credentials → {:?}", error.kind())
                    }
                    Err(error) => println!("GET /api/v1/me with old credentials → {error}"),
                }
                return Ok(());
            }
            // The server wants a 2FA code (first time, or again after a wrong one).
            Err(Error::Api(error)) => match error.kind() {
                ApiErrorKind::TwoFactorRequired(challenge)
                | ApiErrorKind::TwoFactorInvalid(challenge) => {
                    println!("\n{error}");
                    code = Some(prompt(&format!("2FA code ({:?})", challenge.method))?);
                }
                kind => {
                    println!("\nLogin failed: {error} → {kind:?}");
                    return Ok(());
                }
            },
            Err(error) => {
                println!("\nLogin failed: {error}");
                return Ok(());
            }
        }
    }
}

fn prompt(label: &str) -> io::Result<String> {
    print!("{label}: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}
