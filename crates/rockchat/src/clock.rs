//! Times of day as you like them: "14:05" or "2:05 PM", as the setting
//! says, or as the OS writes them.
//!
//! The OS is asked in the background, at start and whenever the window
//! comes to the front (a change in its settings isn't announced):
//! - macOS: its own date formatter, which knows the region's custom and the
//!   24-hour switch in System Settings;
//! - Linux: GNOME's clock setting on GNOME; elsewhere the locale's way of
//!   writing a time (`LC_TIME`).

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{App, AppContext as _};
use jiff::ZonedDateTime;

use crate::settings::{Settings, TimeFormat};

/// Whether the OS writes times with AM and PM.
static OS_TWELVE_HOUR: AtomicBool = AtomicBool::new(false);

/// The time of day of `at`, to the minute.
pub fn time(at: &ZonedDateTime, cx: &App) -> String {
    let twelve_hour = match Settings::get(cx).time_format {
        TimeFormat::System => OS_TWELVE_HOUR.load(Ordering::Relaxed),
        TimeFormat::TwelveHour => true,
        TimeFormat::TwentyFourHour => false,
    };
    write(at, twelve_hour)
}

fn write(at: &ZonedDateTime, twelve_hour: bool) -> String {
    let format = if twelve_hour { "%-I:%M %p" } else { "%H:%M" };
    at.strftime(format).to_string()
}

/// Asks the OS again, off the main thread; redraws if its answer changed.
pub fn refresh(cx: &mut App) {
    let asked = cx.background_spawn(async { twelve_hour() });
    cx.spawn(async move |cx| {
        let twelve_hour = asked.await;
        if OS_TWELVE_HOUR.swap(twelve_hour, Ordering::Relaxed) != twelve_hour {
            log::debug!(
                "clock: the system's is {}-hour",
                if twelve_hour { 12 } else { 24 }
            );
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

#[cfg(target_os = "macos")]
fn twelve_hour() -> bool {
    use objc2_foundation::{NSDateFormatter, NSLocale, NSString};

    // "j": the hour as this locale prefers it. Comes back as a pattern,
    // e.g. "HH" or "h a".
    let pattern = NSDateFormatter::dateFormatFromTemplate_options_locale(
        &NSString::from_str("j"),
        0,
        Some(&NSLocale::autoupdatingCurrentLocale()),
    );
    pattern.is_some_and(|pattern| pattern_is_twelve_hour(&pattern.to_string()))
}

/// Whether a Unicode date pattern has a 12-hour hour (`h` or `K`), outside
/// its quoted words ("HH 'h'" is French for 24-hour).
#[cfg(any(target_os = "macos", test))]
fn pattern_is_twelve_hour(pattern: &str) -> bool {
    pattern
        .split('\'')
        .step_by(2)
        .any(|unquoted| unquoted.contains(['h', 'K']))
}

#[cfg(target_os = "linux")]
fn twelve_hour() -> bool {
    use crate::scrolling::output;

    // Only on GNOME: elsewhere the setting may be there, but nobody set it.
    let gnome = std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|desktop| desktop.split(':').any(|name| name == "GNOME"));
    if gnome
        && let Some(format) = output(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "clock-format"],
        )
    {
        return format.contains("12h");
    }
    output("locale", &["t_fmt"]).is_some_and(|format| locale_is_twelve_hour(&format))
}

/// Whether a locale's time format (`strftime`'s codes) is a 12-hour one.
#[cfg(any(target_os = "linux", test))]
fn locale_is_twelve_hour(format: &str) -> bool {
    ["%r", "%I", "%l", "%p", "%P"]
        .iter()
        .any(|code| format.replace("%-", "%").contains(code))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn twelve_hour() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_both_ways() {
        let at = |hour, minute| {
            jiff::civil::date(2026, 12, 16)
                .at(hour, minute, 0, 0)
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .unwrap()
        };
        assert_eq!(write(&at(14, 5), false), "14:05");
        assert_eq!(write(&at(14, 5), true), "2:05 PM");
        assert_eq!(write(&at(0, 30), false), "00:30");
        assert_eq!(write(&at(0, 30), true), "12:30 AM");
        assert_eq!(write(&at(12, 0), true), "12:00 PM");
    }

    /// Only that asking works: the answer is this machine's.
    #[test]
    fn the_system_can_be_asked() {
        println!("12-hour here: {}", twelve_hour());
    }

    #[test]
    fn the_systems_patterns() {
        for pattern in ["h a", "h\u{202f}a", "Bh"] {
            assert!(pattern_is_twelve_hour(pattern), "{pattern}");
        }
        for pattern in ["HH", "HH 'h'", "HH 'Uhr'"] {
            assert!(!pattern_is_twelve_hour(pattern), "{pattern}");
        }
        for format in ["%r", "%I:%M:%S %p", "%-I:%M:%S %P"] {
            assert!(locale_is_twelve_hour(format), "{format}");
        }
        for format in ["%T", "%H:%M:%S"] {
            assert!(!locale_is_twelve_hour(format), "{format}");
        }
    }
}
