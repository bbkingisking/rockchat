//! What every Mac app has: the menu bar (rockchat, Edit, Window) and the
//! keys that go with it, Cmd+W to close a window, Cmd+Q to quit and so
//! on. The same keys with Ctrl elsewhere, where there's no menu bar.

use gpui_kit::base::input;
use gpui_kit::*;

use crate::updates::CheckForUpdates;
use crate::workspace::OpenSettings;

actions!(
    app,
    [
        /// Quits rockchat.
        Quit,
        /// Hides rockchat's windows.
        Hide,
        /// Hides every other app's windows.
        HideOthers,
        /// Shows every app's windows again.
        ShowAll,
        /// Minimizes the window in front.
        Minimize,
        /// Zooms the window in front (the green button).
        Zoom,
        /// Closes the window in front.
        CloseWindow,
    ]
);

/// Cmd on macOS, Ctrl elsewhere.
const fn key(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(key("cmd-q", "ctrl-q"), Quit, None),
        KeyBinding::new(key("cmd-w", "ctrl-w"), CloseWindow, None),
        KeyBinding::new(key("cmd-m", "ctrl-m"), Minimize, None),
        KeyBinding::new(key("cmd-h", "ctrl-alt-h"), Hide, None),
        KeyBinding::new(key("alt-cmd-h", "ctrl-alt-shift-h"), HideOthers, None),
    ]
}

/// Sets up the menu bar and its keys. Call once, before opening windows.
pub fn install(cx: &mut App) {
    cx.bind_keys(key_bindings());
    cx.on_action(|_: &Quit, cx| {
        log::debug!("quitting");
        cx.quit();
    });
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| in_front(cx, |window| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| in_front(cx, |window| window.zoom_window()));
    cx.on_action(|_: &CloseWindow, cx| {
        // The main window: `close_main`, as for its close button.
        // The main window, as the `closing` setting says: keep running
        // (hides the app on macOS; on Linux closes to the tray, if one's
        // shown and someone's logged in, else quits) or quit.
        if let Some(main) = main_window(cx)
            && cx.active_window() == Some(main)
        {
            log::debug!("Ctrl+W (Cmd+W) on the main window");
            close_main(main, cx);
            return;
        }
        log::debug!("closing the window in front");
        in_front(cx, |window| window.remove_window());
    });
    // If every window does close after all, quit.
    cx.on_window_closed(|cx, _| {
        #[cfg(target_os = "linux")]
        if crate::tray::hidden(cx) {
            log::debug!("the window closed to the tray: still running");
            return;
        }
        if cx.windows().is_empty() {
            log::debug!("the last window closed: quitting");
            cx.quit();
        }
    })
    .detach();

    cx.set_menus([
        // macOS titles the first menu with the app's name, whatever it's called.
        Menu::new("rockchat").items([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide rockchat", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit rockchat", Quit),
        ]),
        // The text fields' own actions, so their keys show in the menu and
        // macOS's services and dictation find them.
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
        ]),
    ]);
}

/// Does something to the window in front, if there is one. Just after
/// the key that asked has been handled: until then GPUI is busy with that
/// window, and reaching into it fails.
/// The main window: closing it hides the app rather than ending it.
struct MainWindow(AnyWindowHandle);

impl Global for MainWindow {}

pub fn main_window(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<MainWindow>().map(|main| main.0)
}

pub fn set_main_window(window: AnyWindowHandle, cx: &mut App) {
    cx.set_global(MainWindow(window));
}

/// Clicking the Dock icon (or opening the app again) while it runs: brings
/// the main window back, even if it was minimized. For `Application::on_reopen`.
pub fn reopened(cx: &mut App) {
    log::debug!("reopened: showing the main window");
    if let Some(main) = cx.try_global::<MainWindow>().map(|main| main.0) {
        _ = cx.update_window(main, |_, window, _| window.activate_window());
    }
}

fn in_front(cx: &mut App, act: impl FnOnce(&mut Window) + 'static) {
    let Some(handle) = cx.active_window() else {
        log::debug!("no window in front");
        return;
    };
    cx.defer(move |cx| {
        if let Err(error) = cx.update_window(handle, |_, window, _| act(window)) {
            log::warn!("couldn't reach the window in front: {error}");
        }
    });
}

/// Closes the main window as the `closing` setting says: keep running
/// (hides the app on macOS; on Linux closes to the tray, if one's shown and
/// someone's logged in, else quits) or quit. For Ctrl+W (Cmd+W) and the
/// window's own close (its button, or the compositor's: Super+Shift+Q on
/// sway) alike. Quitting is Ctrl+Q (Cmd+Q) or the tray's Quit.
pub fn close_main(main: AnyWindowHandle, cx: &mut App) {
    if crate::settings::Settings::get(cx).closing == crate::settings::Closing::Quit {
        log::debug!("closing the main window: quitting, as set");
        cx.quit();
        return;
    }
    if cfg!(target_os = "macos") {
        log::debug!("closing the main window: hiding the app, still running");
        cx.hide();
        return;
    }
    #[cfg(target_os = "linux")]
    if crate::tray::shown(cx)
        && let Some(handoff) = crate::workspace::for_tray(cx)
    {
        crate::tray::hide(handoff, cx);
        cx.defer(move |cx| {
            _ = cx.update_window(main, |_, window, _| window.remove_window());
        });
        return;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = main;
    log::debug!("closing the main window: no tray to go to, quitting");
    cx.quit();
}

#[cfg(test)]
mod tests {
    #[test]
    fn key_bindings_parse() {
        assert!(!super::key_bindings().is_empty());
    }
}
