use gpui_kit::component::label::Label;
use gpui_kit::*;

/// The root view of the window. It holds no state yet.
struct Rochat;

impl Render for Rochat {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(Label::new("rochat"))
    }
}

fn main() {
    // `Assets` bundles the icons GPUI Kit components draw.
    gpui_kit::application().with_assets(assets::Assets).run(|cx| {
        // Sets up themes and component state; must run before any window opens.
        init(cx);

        // Wraps our view in a `Root`, which hosts dialogs and notifications.
        open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Rochat))
            .detach_and_log_err(cx);
    });
}
