mod tokio_bridge;

use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme, Theme};
use gpui_kit::*;
use rocketchat_api::Client;

/// The root view of the window.
struct Rochat {
    /// The line the window shows. Temporary, until there is a login screen.
    status: SharedString,
    /// The server check in flight. Dropping a `Task` cancels it, so the view keeps it.
    _server_check: Task<()>,
    /// Keeps the "OS appearance changed" callback alive; dropping it would unsubscribe.
    _appearance: Subscription,
}

impl Rochat {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // `init` starts in light mode; switch to whatever the OS uses right now...
        Theme::sync_system_appearance(Some(window), cx);

        // ...and follow it whenever the OS setting changes.
        let _appearance = cx.observe_window_appearance(window, |_, window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        });

        // Runs on GPUI's main-thread executor. `this` is a weak handle to this view:
        // the view may be gone (window closed) by the time the server answers.
        let _server_check = cx.spawn(async move |this, cx| {
            let status = check_server().await;
            // Fails only if the view is gone; then there's nothing to update.
            _ = this.update(cx, |view, cx| {
                view.status = status;
                cx.notify(); // Ask GPUI to render the view again.
            });
        });

        Self {
            status: "Checking the server…".into(),
            _server_check,
            _appearance,
        }
    }
}

/// Asks the server in `RC_URL` for its version, and describes the outcome in one line.
async fn check_server() -> SharedString {
    let Ok(server) = std::env::var("RC_URL") else {
        return "Set RC_URL to your Rocket.Chat server's address.".into();
    };

    // The library needs tokio, so the request runs there; we just await the result.
    let url = server.clone();
    let result = tokio_bridge::run(async move { Client::new(url)?.server_info().await }).await;

    match result {
        Ok(info) => format!("{server} runs Rocket.Chat {}", info.version).into(),
        Err(error) => format!("{server}: {error}").into(),
    }
}

impl Render for Rochat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            // `Root` paints nothing, so the view paints the theme's colors itself.
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(Label::new(self.status.clone()))
    }
}

fn main() {
    // `Assets` bundles the icons GPUI Kit components draw.
    gpui_kit::application()
        .with_assets(assets::Assets)
        .run(|cx| {
            // Sets up themes and component state; must run before any window opens.
            init(cx);

            // Wraps our view in a `Root`, which hosts dialogs and notifications.
            open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Rochat::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}
