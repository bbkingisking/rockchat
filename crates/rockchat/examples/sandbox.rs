//! rockchat against the fake server, to try it out without a real account:
//!
//!     cargo run --example sandbox
//!
//! Starts the fake server on a free port, then the app, already logged in
//! to it. The app keeps its settings, cache and login in a folder of its own
//! (emptied at every start), so your real ones aren't touched. The fake
//! server's commands (`say`, `chatter 5`, ...) work in this terminal.

// The fake server's modules, as they are in its crate: their `crate::`
// paths work because they sit at this crate's top too.
#[path = "../../fake-server/src/commands.rs"]
mod commands;
#[path = "../../fake-server/src/files.rs"]
mod files;
#[path = "../../fake-server/src/markup.rs"]
mod markup;
#[path = "../../fake-server/src/rest.rs"]
mod rest;
#[path = "../../fake-server/src/world.rs"]
mod world;
#[path = "../../fake-server/src/ws.rs"]
mod ws;

use std::sync::{Arc, Mutex};

fn main() {
    // Any free port: taken now, before anything else runs, so that it can
    // go in FAKE_PORT, where the fake server looks for it.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("no free port");
    let port = listener.local_addr().expect("a bound port").port();
    // SAFETY: no other threads yet.
    unsafe { std::env::set_var("FAKE_PORT", port.to_string()) };
    listener
        .set_nonblocking(true)
        .expect("tokio needs it nonblocking");

    let mut world = world::generate();
    // As the fake server on its own does: logins from earlier runs work.
    world.load_tokens();
    let me = world.me().id.clone();
    let world = Arc::new(Mutex::new(world));
    let app = rest::router(world.clone());

    // The server on a thread of its own: the app needs the main one.
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
        runtime.block_on(async move {
            let listener =
                tokio::net::TcpListener::from_std(listener).expect("a tokio listener");
            tokio::spawn(commands::run(world));
            axum::serve(listener, app).await.expect("server failed");
        });
    });

    let server = format!("http://localhost:{port}");
    let home = std::env::temp_dir().join("rockchat-sandbox");
    // A fresh start every time, like the fake server's made-up world.
    _ = std::fs::remove_dir_all(&home);

    println!("sandbox: fake Rocket.Chat server on {server}");
    println!("sandbox: the app keeps its things in {}", home.display());
    println!(
        "sandbox: after logging out, log in again as {}, password {}, 2FA code {}",
        world::USERNAME,
        world::PASSWORD,
        world::TWO_FACTOR_CODE
    );
    println!();
    println!("{}", commands::HELP);
    println!();

    rockchat::run_sandbox(rockchat::Sandbox {
        home,
        server,
        user_id: me,
        auth_token: world::PAT.to_owned(),
    });
}
