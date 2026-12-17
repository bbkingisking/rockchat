//! Desktop notifications: the server says what's worth one (its notification
//! stream follows the user's preferences: DMs, mentions, ...); we show it
//! through the OS, and clicking it opens the room. Whether at all, and with
//! the message's text or not, are settings.
//!
//! macOS shows them only for an app bundle (`scripts/bundle-macos.sh`); `cargo run` logs
//! that they're off.

use gpui_kit::{App, SharedString, SystemNotification};
use rocketchat_api::notification::Notification;
use rocketchat_api::room::RoomKind;

use crate::settings::Settings;

/// Tags are "room:<id>": one notification per room, the newest replacing the
/// one before, and the tag says which room a click opens.
const TAG_PREFIX: &str = "room:";

/// Shows `notification`, if the settings want it. `person_name` is your own name for its sender, if
/// you gave them one (overrides).
pub fn show(notification: &Notification, person_name: Option<&str>, cx: &App) {
    let settings = Settings::get(cx);
    if !settings.notifications {
        log::debug!("notification: not shown, they're off in settings");
        return;
    }
    let direct = notification.room_kind == Some(RoomKind::Direct);
    // A DM's title is the sender: your name for them wins.
    let title = match person_name {
        Some(name) if direct => name.to_owned(),
        _ => notification.title.clone(),
    };
    log::debug!(
        "notification: showing one for room {} ({:?}), {} its text",
        notification.room_id,
        notification.room_kind,
        if settings.notification_text {
            "with"
        } else {
            "without"
        }
    );
    cx.show_system_notification(SystemNotification {
        tag: format!("{TAG_PREFIX}{}", notification.room_id).into(),
        title: title.into(),
        body: if settings.notification_text {
            notification.text.clone().into()
        } else {
            "New message".into()
        },
        actions: Vec::new(),
    });
}

/// Once at startup: clicking a notification brings the app forward and
/// opens its room.
pub fn on_click(cx: &App) {
    cx.on_system_notification_response(|response, cx| {
        let Some(room_id) = response.tag.strip_prefix(TAG_PREFIX) else {
            return;
        };
        log::debug!("notification: clicked, opening room {room_id}");
        // Closed to the tray: open the window, and the room once it's ready.
        #[cfg(target_os = "linux")]
        if crate::tray::hidden(cx) {
            cx.set_global(crate::workspace::RoomToOpen(room_id.to_owned()));
            crate::tray::open(cx);
            return;
        }
        cx.activate(true);
        crate::workspace::open_room_by_id(SharedString::from(room_id.to_owned()), cx);
    });
}

/// Takes back the room's notification, e.g. once it's been read here.
pub fn dismiss(room_id: &str, cx: &App) {
    cx.dismiss_system_notification(&format!("{TAG_PREFIX}{room_id}"))
        .detach();
}
