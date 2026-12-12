//! rockchat against the dummy server, to try it out without a real account:
//!
//!     cargo run --example sandbox
//!
//! Starts the dummy server on a free port, then the app, its login screen
//! filled in for it: one click logs in. The app keeps its settings, cache and login in a folder of its own
//! (emptied at every start), so your real ones aren't touched. The dummy
//! server's commands (`say`, `chatter 5`, ...) work in this terminal.
//!
//! Unattended, logged in by itself, its log in full, commands from a script:
//!
//!     (sleep 10; echo say general) | ROCKCHAT_LOG_IN=1 RUST_LOG=rockchat=debug \
//!         cargo run --example sandbox

// The dummy server's modules (examples/dummy): their `crate::` paths work
// because they sit at this crate's top here too, as in the dummy's own.
#[path = "dummy/commands.rs"]
mod commands;
#[path = "../src/emoji_names.rs"]
#[allow(dead_code)]
mod emoji_names;
#[path = "dummy/files.rs"]
mod files;
#[path = "dummy/markup.rs"]
mod markup;
#[path = "dummy/rest.rs"]
mod rest;
#[path = "dummy/world.rs"]
mod world;
#[path = "dummy/ws.rs"]
mod ws;

use std::sync::{Arc, Mutex};

fn main() {
    // Any free port: taken now, before anything else runs, so that it can
    // go in DUMMY_PORT, where the dummy server looks for it.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("no free port");
    let port = listener.local_addr().expect("a bound port").port();
    let server = format!("http://localhost:{port}");
    // SAFETY: no other threads yet.
    unsafe {
        std::env::set_var("DUMMY_PORT", port.to_string());
        // What the app's login screen is filled in with.
        std::env::set_var("ROCKCHAT_SERVER", &server);
        std::env::set_var("ROCKCHAT_USERNAME", world::USERNAME);
        std::env::set_var("ROCKCHAT_PASSWORD", world::PASSWORD);
    }
    listener
        .set_nonblocking(true)
        .expect("tokio needs it nonblocking");

    let mut world = world::generate();
    // As the dummy server on its own does: logins from earlier runs work.
    world.load_tokens();
    let world = Arc::new(Mutex::new(world));
    let app = rest::router(world.clone());

    // The server on a thread of its own: the app needs the main one.
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("a tokio listener");
            tokio::spawn(commands::run(world));
            axum::serve(listener, app).await.expect("server failed");
        });
    });

    let home = std::env::temp_dir().join("rockchat-sandbox");
    // A fresh start every time, like the dummy server's made-up world.
    _ = std::fs::remove_dir_all(&home);

    println!("sandbox: dummy Rocket.Chat server on {server}");
    println!("sandbox: the app keeps its things in {}", home.display());
    println!(
        "sandbox: the login screen is filled in: {}, password {}{}",
        world::USERNAME,
        world::PASSWORD,
        if world::two_factor() {
            format!(", 2FA code {}", world::TWO_FACTOR_CODE)
        } else {
            String::new()
        }
    );
    println!();
    println!("{}", commands::HELP);
    println!();

    rockchat::run_sandbox(rockchat::Sandbox { home });
}
