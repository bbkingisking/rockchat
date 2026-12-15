//! The dummy server: a pretend Rocket.Chat server, for developing the app
//! without touching a real one. Run it with `cargo run --example dummy`, then
//! point the app (or the probe) at the address it prints.

mod commands;
// The app's emoji names, so the dummy reads and sends the same.
#[path = "../../src/emoji_names.rs"]
#[allow(dead_code)]
mod emoji_names;
mod files;
mod markup;
mod rest;
mod world;
mod ws;

use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response;

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("DUMMY_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3000);
    let mut world = world::generate();
    world.load_tokens();
    let me = world.me().id.clone();
    let rooms = world.rooms.len();
    let world = Arc::new(Mutex::new(world));
    let app = rest::router(world.clone()).layer(middleware::from_fn(log));

    // Only this machine can connect.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap_or_else(|error| panic!("can't listen on port {port}: {error}"));

    println!("dummy Rocket.Chat server on http://localhost:{port} ({rooms} rooms)");
    println!();
    let code = if world::two_factor() {
        format!(", 2FA code {}", world::TWO_FACTOR_CODE)
    } else {
        ", no 2FA (DUMMY_2FA=1 asks for it)".to_owned()
    };
    if !world::data_export() {
        println!("  data exports are off (DUMMY_NO_EXPORT=1)");
    }
    if !world::access_tokens_allowed() {
        println!("  no personal access tokens for the tester (DUMMY_NO_TOKENS=1)");
    }
    if world::requires_two_factor() {
        println!("  the user role requires 2FA (DUMMY_REQUIRE_2FA=1)");
    }
    if !world::password_reset() {
        println!("  password reset is off (DUMMY_NO_RESET=1)");
    }
    match world::sign_up_mode().as_str() {
        "" => {}
        mode => println!("  sign-ups: {mode} (DUMMY_SIGN_UP)"),
    }
    match world::single_sign_on().as_str() {
        "" => {}
        "1" => {
            println!("  single sign-on: a pretend service that comes back to the app (DUMMY_SSO)")
        }
        mode => println!(
            "  single sign-on: the old flow ({mode}), which can't reach the app (DUMMY_SSO)"
        ),
    }
    if let Ok(version) = std::env::var("DUMMY_VERSION") {
        println!("  pretends to be Rocket.Chat {version} (DUMMY_VERSION)");
    }
    if world::password_rules() {
        println!("  new passwords follow 8.0's default rules (DUMMY_PASSWORD_RULES=1)");
    }
    println!(
        "  app:   server http://localhost:{port}, username {}, password {}{code}",
        world::USERNAME,
        world::PASSWORD,
    );
    println!(
        "         or filled in: ROCKCHAT_SERVER=http://localhost:{port} ROCKCHAT_USERNAME={} ROCKCHAT_PASSWORD={} cargo run",
        world::USERNAME,
        world::PASSWORD,
    );
    println!(
        "  invite: rocketchat://invite?host=localhost:{port}&path=invite/{}&secure=no",
        world::INVITE
    );
    println!(
        "  probe: RC_URL=http://localhost:{port} RC_USER={me} RC_PAT={} cargo run -p rocketchat-api --example probe",
        world::PAT
    );
    println!();
    println!("{}", commands::HELP);
    println!();
    tokio::spawn(commands::run(world));

    axum::serve(listener, app).await.expect("server failed");
}

/// Prints each request and its answer's status.
async fn log(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    println!("{method} {path} → {}", response.status().as_u16());
    response
}
