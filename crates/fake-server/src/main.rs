//! A pretend Rocket.Chat server, for developing the app without touching a
//! real one. Run it with `cargo run -p fake-server`, then point the app (or
//! the probe) at the address it prints.

mod rest;
mod world;

use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response;

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("FAKE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3000);
    let world = world::generate();
    let me = world.me().id.clone();
    let rooms = world.rooms.len();
    let app = rest::router(Arc::new(Mutex::new(world))).layer(middleware::from_fn(log));

    // Only this machine can connect.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap_or_else(|error| panic!("can't listen on port {port}: {error}"));

    println!("fake Rocket.Chat server on http://localhost:{port} ({rooms} rooms)");
    println!();
    println!(
        "  app:   server http://localhost:{port}, username {}, password {}, 2FA code {}",
        world::USERNAME,
        world::PASSWORD,
        world::TWO_FACTOR_CODE
    );
    println!(
        "  probe: RC_URL=http://localhost:{port} RC_USER={me} RC_PAT={} cargo run -p rocketchat-api --example probe",
        world::PAT
    );
    println!();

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
