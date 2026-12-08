use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme, Theme};
use gpui_kit::*;

/// The root view of the window.
struct Rochat {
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

        Self { _appearance }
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
            .child(Label::new("rochat"))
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
