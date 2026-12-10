//! Where rockchat keeps things on disk: settings, the cache, saved logins.
//! In one place so that the sandbox (`examples/sandbox.rs`) can move all of
//! it into a folder of its own, away from your real ones.

use std::path::PathBuf;
use std::sync::OnceLock;

/// The sandbox's folder, if this is a sandbox run.
static SANDBOX: OnceLock<PathBuf> = OnceLock::new();

/// Makes this run a sandbox: everything goes under `home`, and saved logins
/// go in a file there rather than the Keychain. Call before anything else.
pub fn sandbox(home: PathBuf) {
    log::debug!("paths: sandboxed in {}", home.display());
    SANDBOX.set(home).expect("sandboxed twice");
}

/// Whether this is a sandbox run.
pub fn sandboxed() -> bool {
    SANDBOX.get().is_some()
}

/// Settings and state: `~/Library/Application Support/rockchat` on macOS,
/// `~/.config/rockchat` on Linux.
pub fn config_dir() -> Option<PathBuf> {
    folder("config", dirs::config_dir)
}

/// What can be fetched again: `~/Library/Caches/rockchat` on macOS,
/// `~/.cache/rockchat` on Linux.
pub fn cache_dir() -> Option<PathBuf> {
    folder("cache", dirs::cache_dir)
}

/// Data that isn't settings: `~/Library/Application Support/rockchat` on
/// macOS, `~/.local/share/rockchat` on Linux.
pub fn data_dir() -> Option<PathBuf> {
    folder("data", dirs::data_dir)
}

fn folder(in_sandbox: &str, usual: fn() -> Option<PathBuf>) -> Option<PathBuf> {
    match SANDBOX.get() {
        Some(home) => Some(home.join(in_sandbox)),
        None => Some(usual()?.join("rockchat")),
    }
}
