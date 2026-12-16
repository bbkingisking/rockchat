//! Which way the OS scrolls: "natural" (content follows the fingers, the
//! default on macOS and GNOME) or the traditional way. GPUI doesn't say, so
//! a swiped bubble would move against the fingers for half the people.
//!
//! Read from the OS's settings in the background, at start and whenever
//! the window comes to the front (a change in the settings isn't announced):
//! - macOS: the global `com.apple.swipescrolldirection` (missing means
//!   natural);
//! - Linux: GNOME's touchpad `natural-scroll`. Other desktops keep it per
//!   device, with no one place to read; they're taken as natural.

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{App, AppContext as _};

static NATURAL: AtomicBool = AtomicBool::new(true);

/// Whether scrolling is natural: content moves with the fingers.
pub fn natural() -> bool {
    NATURAL.load(Ordering::Relaxed)
}

/// Reads the OS's setting again, off the main thread (it runs a command).
pub fn refresh(cx: &mut App) {
    cx.background_spawn(async {
        let natural = read();
        if NATURAL.swap(natural, Ordering::Relaxed) != natural {
            log::debug!(
                "scrolling: {}",
                if natural { "natural" } else { "traditional" }
            );
        }
    })
    .detach();
}

#[cfg(target_os = "macos")]
fn read() -> bool {
    // "0" when natural scrolling is off; an error when it was never changed.
    output(
        "defaults",
        &["read", "-g", "com.apple.swipescrolldirection"],
    )
    .is_none_or(|value| value != "0")
}

#[cfg(target_os = "linux")]
fn read() -> bool {
    output(
        "gsettings",
        &[
            "get",
            "org.gnome.desktop.peripherals.touchpad",
            "natural-scroll",
        ],
    )
    .is_none_or(|value| value != "false")
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read() -> bool {
    true
}

/// What a command printed, trimmed; `None` if it failed or isn't there.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
