//! The settings window: `lucille-settings-gpui`'s, given our pages. Every
//! row is a setting in `settings.yaml` (see `settings.rs`); what isn't one
//! but belongs near is a link in the sidebar, marked as leading elsewhere:
//! your account, which is on the server and has its own window.
//!
//! One window at most: asking again brings it to the front.

use gpui_kit::*;
use lucille_settings_gpui::{Link, Page, Row, SettingsView};

use crate::server_logo;
use crate::settings::{self, Settings};
use crate::workspace::Workspace;

/// The open settings window, if there is one.
struct Open(AnyWindowHandle);

impl Global for Open {}

/// Opens the settings window, or brings it to the front if it's open.
/// `workspace`, while logged in, is what My account opens from, and what
/// shows the server's logo.
pub fn open(workspace: WeakEntity<Workspace>, cx: &mut App) {
    if let Some(Open(handle)) = cx.try_global::<Open>()
        && cx
            .update_window(*handle, |_, window, _| window.activate_window())
            .is_ok()
    {
        log::debug!("settings window: already open, bringing it to the front");
        return;
    }
    log::debug!("settings window: opening");
    let size = size(px(820.), px(560.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("Settings".into()),
            ..Default::default()
        }),
        window_min_size: Some(gpui_kit::size(px(560.), px(360.))),
        // On Linux, a window with a parent (the main one): tiling compositors
        // like sway float it instead of tiling it. On macOS, `Floating` would
        // keep it above every app, so there it's a normal window.
        kind: if cfg!(target_os = "macos") {
            WindowKind::Normal
        } else {
            WindowKind::Floating
        },
        ..Default::default()
    };
    let opening = open_window(options, cx, move |window, cx| {
        cx.new(|cx| SettingsWindow::new(workspace, window, cx))
    });
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, _)) => cx.update(|cx| cx.set_global(Open(handle))),
        Err(error) => log::warn!("couldn't open the settings window: {error}"),
    })
    .detach();
}

fn pages(workspace: WeakEntity<Workspace>) -> [Page<Settings>; 5] {
    [
        Page::new("Appearance")
            .row(
                Row::stepper("Text size", Settings::FONT_SIZE, " px")
                    .description("The text size in pixels; spacing, bubbles and icons follow it."),
            )
            .row(
                Row::choices("Theme", Settings::APPEARANCE)
                    .description("Light or dark, or follow the system."),
            )
            .row(
                Row::choices("Reduce motion", Settings::REDUCE_MOTION).description(
                    "Keep animated emoji, pictures and transitions still. \
                     System follows the OS's Reduce motion.",
                ),
            )
            .row(
                Row::choices("Time format", Settings::TIME_FORMAT)
                    .description("2:05 PM or 14:05, or follow the system."),
            )
            .row(
                Row::toggle("Code colors", Settings::CODE_COLORS)
                    .description("Syntax highlighting for code blocks."),
            )
            .row(logo(workspace)),
        Page::new("Window").row(
            Row::choices("Closing the window", Settings::CLOSING).description(
                if cfg!(target_os = "macos") {
                    "What should happen after the last window is closed. Keep running: \
                 rockchat stays in the Dock. Quit: rockchat exits when its last window \
                 is closed."
                } else {
                    "What should happen after the last window is closed. Keep running: \
                 rockchat stays in the tray (if there is one). Quit: rockchat exits \
                 when its last window is closed."
                },
            ),
        ),
        Page::new("Keyboard")
            .row(
                Row::choices("Send messages with", Settings::SEND_WITH).description(
                    if cfg!(target_os = "macos") {
                        "Shift+Enter starts a new line; with ⌘Enter, Enter does too."
                    } else {
                        "Shift+Enter starts a new line; with Ctrl+Enter, Enter does too."
                    },
                ),
            )
            .row(
                Row::toggle("Vim mode", Settings::VIM_MODE)
                    .description("Vim keys outside the composer; ? lists them."),
            ),
        Page::new("Notifications")
            .row(
                Row::toggle("Notifications", Settings::NOTIFICATIONS)
                    .description("Show a notification for direct messages, mentions and the like."),
            )
            .row(
                Row::toggle("Message text", Settings::NOTIFICATION_TEXT)
                    .description("Show what was written, not only who wrote or where."),
            ),
        Page::new("Updates").row(
            Row::choices("Automatic updates", Settings::UPDATES).description(
                "Notify: Automatically install updates and prompt for an application \
                 restart. Quiet: Automatically install updates in the background, without \
                 any UI notifications. Off: Never automatically check or install updates.",
            ),
        ),
    ]
}

/// The server's logo: a file chosen is checked and copied before it's set.
fn logo(workspace: WeakEntity<Workspace>) -> Row<Settings> {
    let shown = workspace.clone();
    Row::file("Server logo", Settings::SERVER_LOGO, move |from, cx| {
        let workspace = workspace.clone();
        cx.spawn(async move |cx| {
            let kept = cx
                .background_spawn(async move { server_logo::keep(&from) })
                .await;
            match &kept {
                // Perhaps the same name with something else in it, which the
                // setting doesn't show.
                Ok(_) => {
                    _ = workspace.update(cx, |workspace, cx| {
                        workspace
                            .server_logo()
                            .update(cx, |logo, cx| logo.reload(cx));
                    })
                }
                Err(why) => log::debug!("logo not taken: {why}"),
            }
            kept
        })
    })
    .description("An animated logo that plays on loop while hovered.")
    .problem(move |cx| {
        let workspace = shown.upgrade()?;
        let logo = workspace.read(cx).server_logo().read(cx);
        logo.problem().map(str::to_owned)
    })
}

/// Lucille's view, in our font.
struct SettingsWindow {
    view: Entity<SettingsView<Settings>>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = cx.new(|cx| {
            let account = workspace.clone();
            let logged_in = workspace.clone();
            SettingsView::new(settings::store(cx), pages(workspace.clone()), window, cx).link(
                // Your account isn't a setting of this machine's: it's on
                // the server.
                Link::new("My account", move |_, cx| {
                    _ = account.update(cx, |workspace, cx| workspace.open_account(cx));
                })
                .visible(move |_| logged_in.upgrade().is_some()),
            )
        });
        let mut subscriptions = vec![
            // Follow the OS's light or dark when the theme does.
            cx.observe_window_appearance(window, |_, window, cx| {
                settings::apply(window.appearance(), cx)
            }),
        ];
        // What the view shows that isn't in the store: the logo's problem,
        // and My account only while logged in.
        if let Some(workspace) = workspace.upgrade() {
            let redraw = |this: &mut Self, cx: &mut Context<Self>| {
                this.view.update(cx, |_, cx| cx.notify());
            };
            let logo = workspace.read(cx).server_logo().clone();
            subscriptions.push(cx.observe(&logo, move |this, _, cx| redraw(this, cx)));
            subscriptions.push(cx.observe_release(&workspace, move |this, _, cx| redraw(this, cx)));
        }
        Self {
            view,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .font(crate::fonts::ui(cx))
            .child(self.view.clone())
    }
}
