//! Commands typed into the dummy server's terminal, to stage situations a
//! real server won't produce on demand.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::task::JoinHandle;

use crate::rest::Shared;
use crate::world::Change;

pub const HELP: &str = "\
commands:
  say [room]         someone writes, in that room (by name) or a random one
  chatter <seconds>  someone writes every so often; `chatter 0` stops
  status <user> <s>  someone's status becomes online, away, busy or offline
  drop               close every websocket (clients should reconnect)
  silence            go quiet on every websocket (clients should notice in ~60 s)
  revoke             every login token stops working (dummy-pat survives)
  help";

/// Reads commands from the terminal until it closes.
pub async fn run(world: Shared) {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut chatter: Option<JoinHandle<()>> = None;
    while let Ok(Some(line)) = lines.next_line().await {
        let mut words = line.split_whitespace();
        match (words.next(), words.next()) {
            (None, _) => {}
            (Some("say"), room) => say(&world, room),
            (Some("status"), Some(user)) => {
                let status = words.next().unwrap_or_default();
                match world.lock().unwrap().set_status(user, status) {
                    Ok(what) => println!("status: {what}"),
                    Err(problem) => println!("status: {problem}"),
                }
            }
            (Some("chatter"), seconds) => {
                if let Some(task) = chatter.take() {
                    task.abort();
                }
                match seconds.and_then(|s| s.parse::<u64>().ok()) {
                    Some(0) | None => println!("chatter: off"),
                    Some(seconds) => {
                        println!("chatter: someone writes every {seconds} s");
                        chatter = Some(tokio::spawn(chatter_every(
                            world.clone(),
                            Duration::from_secs(seconds),
                        )));
                    }
                }
            }
            (Some("drop"), _) => {
                _ = world.lock().unwrap().changes.send(Change::Drop);
                println!("dropping every websocket");
            }
            (Some("silence"), _) => {
                _ = world.lock().unwrap().changes.send(Change::Silence);
                println!("going quiet on every websocket");
            }
            (Some("revoke"), _) => {
                let mut world = world.lock().unwrap();
                world.revoke_tokens();
                // Connected clients notice on their next login: drop them.
                _ = world.changes.send(Change::Drop);
                println!("revoked every login token, dropped every websocket");
            }
            (Some("help"), _) => println!("{HELP}"),
            (Some(other), _) => println!("unknown command {other:?}; try `help`"),
        }
    }
}

fn say(world: &Shared, room: Option<&str>) {
    match world.lock().unwrap().say(room) {
        Ok(what) => println!("say: {what}"),
        Err(problem) => println!("say: {problem}"),
    }
}

async fn chatter_every(world: Shared, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.tick().await; // The first tick is immediate; skip it.
    loop {
        tick.tick().await;
        say(&world, None);
    }
}
