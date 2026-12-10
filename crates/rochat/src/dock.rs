//! The app icon's badge: how many rooms have something unread. macOS draws
//! it (the red bubble on the Dock icon); GPUI has no call for it, so this
//! asks AppKit directly. On Linux the tray icon asks for attention instead.

use std::cell::Cell;

thread_local! {
    /// What the badge shows now, so it's only set when it changes.
    static SHOWN: Cell<usize> = const { Cell::new(0) };
}

/// Shows `unread_rooms` on the icon; 0 clears it.
pub fn set_unread(unread_rooms: usize, cx: &gpui_kit::App) {
    #[cfg(target_os = "linux")]
    crate::tray::set_attention(unread_rooms > 0, cx);
    #[cfg(not(target_os = "linux"))]
    let _ = cx;
    if SHOWN.replace(unread_rooms) == unread_rooms {
        return;
    }
    log::debug!("dock: {unread_rooms} unread rooms");
    let label = (unread_rooms > 0).then(|| unread_rooms.to_string());
    platform::set_badge(label.as_deref());
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::NSString;

    pub fn set_badge(label: Option<&str>) {
        // AppKit is main-thread only; GPUI's app code runs there.
        let Some(main_thread) = MainThreadMarker::new() else {
            log::warn!("dock: not on the main thread, badge left as it is");
            return;
        };
        let tile = NSApplication::sharedApplication(main_thread).dockTile();
        let label = label.map(NSString::from_str);
        tile.setBadgeLabel(label.as_deref());
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub fn set_badge(_label: Option<&str>) {}
}
