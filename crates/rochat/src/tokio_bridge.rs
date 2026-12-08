//! Runs async work on tokio from GPUI.
//!
//! `rocketchat-api` is built on reqwest, which needs a tokio runtime. GPUI's
//! executors are not tokio, so the app keeps one small tokio runtime on its own
//! thread and hands network work to it. Awaiting the result of a tokio task works
//! from any executor, so GPUI code can simply `.await` [`run`].
//! (The pattern comes from GPUI Kit's docs on HTTP clients.)

use std::sync::LazyLock;

/// Started the first time it's used, then lives as long as the app.
static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        // Network calls mostly wait; one thread is plenty.
        .worker_threads(1)
        .thread_name("tokio")
        // Turns on tokio's I/O and timers, which reqwest needs.
        .enable_all()
        .build()
        .expect("failed to start the tokio runtime")
});

/// Runs `future` on the tokio runtime and returns its output.
///
/// Note: dropping the returned future (e.g. when a GPUI task is cancelled)
/// does not stop the work on tokio; it finishes and its result is discarded.
pub async fn run<F>(future: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match RUNTIME.spawn(future).await {
        Ok(output) => output,
        // The runtime is never shut down, so the only other way a task ends is a
        // panic. Re-raise that panic here, as if the future had run in place.
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}
