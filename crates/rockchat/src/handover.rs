//! Handing the realtime connection between the window and the tray (Linux),
//! so the app keeps one connection from start to quit: closing the window
//! doesn't drop it (the server would see you go offline for a moment), and
//! bringing the window back doesn't connect again.
//!
//! Whoever reads a connection's events does it through [`unless_given_back`],
//! and returns the events, rather than dropping them, when asked.

use std::future::Future;

/// What a reader was doing when it was asked for the connection back.
pub enum Step<T> {
    Done(T),
    GiveBack,
}

/// `work`, unless the connection is asked for back first. Asking wins a tie,
/// so the next event goes to whoever takes over.
pub async fn unless_given_back<T>(
    work: impl Future<Output = T>,
    give_back: &async_channel::Receiver<()>,
) -> Step<T> {
    futures_lite::future::or(
        async {
            // Asked, or nobody left to ask: stop either way.
            _ = give_back.recv().await;
            Step::GiveBack
        },
        async { Step::Done(work.await) },
    )
    .await
}
