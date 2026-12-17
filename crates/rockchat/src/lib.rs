//! The rockchat app. A library so that examples can start it too (see
//! `examples/sandbox.rs`); `main.rs` just calls [`run`].

mod account_window;
mod attachments;
mod avatars;
mod cache;
mod client_certificates;
mod clock;
mod code_highlight;
mod dock;
mod emoji;
mod emoji_names;
mod emoji_picker;
mod find;
mod fonts;
mod formatting;
mod handover;
mod icons;
#[cfg(target_os = "linux")]
mod instance;
mod links;
mod login;
mod logo;
mod menus;
mod night_sky;
mod notifications;
mod overrides;
mod paths;
mod prefetch;
mod presence;
mod previews;
mod reactions;
mod room_list;
mod room_view;
mod saved_session;
mod scrolling;
mod server_logo;
mod settings;
mod settings_window;
mod state;
mod theme;
mod timeline;
mod tokio_bridge;
#[cfg(target_os = "linux")]
mod tray;
mod trusted_certificates;
mod unsent;
mod updates;
mod uploads;
mod workspace;

use gpui_kit::component::ActiveTheme;
use gpui_kit::*;

use crate::login::{LoggedIn, Login};
use crate::workspace::{LoggedOut, Workspace};

/// What the window shows. The root view is the only place that switches it.
enum Screen {
    Login(Entity<Login>),
    Workspace(Entity<Workspace>),
}

/// The root view of the window.
struct Rockchat {
    screen: Screen,
    /// Listens to the current screen for "I'm done" (logged in / logged out).
    /// Replaced along with the screen; dropping it unsubscribes from the old one.
    _screen_events: Subscription,
    /// Keeps the "OS appearance changed" callback alive; dropping it would unsubscribe.
    _appearance: Subscription,
    /// Re-reads the OS's Reduce Motion when the window comes to the front.
    _activation: Subscription,
}

impl Rockchat {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Closing this window (its close button, or on Linux the
        // compositor's close: Super+Shift+Q on sway) does what Ctrl+W
        // (Cmd+W) does: as the `closing` setting says, keep running (hidden
        // on macOS, in the tray on Linux, so notifications keep coming) or
        // quit. Ctrl+Q (Cmd+Q) and the tray's Quit quit.
        let main = window.window_handle();
        menus::set_main_window(main, cx);
        window.on_window_should_close(cx, move |_, cx| {
            log::debug!("the main window was asked to close");
            menus::close_main(main, cx);
            false
        });

        // `init` starts in light mode; switch to the chosen one (or the
        // OS's), with the chosen text size...
        settings::apply(window.appearance(), cx);

        // ...and again whenever the OS's appearance changes.
        let _appearance = cx.observe_window_appearance(window, |_, window, cx| {
            settings::apply(window.appearance(), cx);
        });

        // Read again whenever the window comes to the front: the settings
        // file (it may have been edited), the OS's Reduce Motion (when set to
        // follow it), scrolling direction and way of writing times, as macOS
        // doesn't tell us when they change.
        scrolling::refresh(cx);
        clock::refresh(cx);
        let _activation = cx.observe_window_activation(window, |_, window, cx| {
            if window.is_window_active() {
                settings::reload(cx);
                scrolling::refresh(cx);
                clock::refresh(cx);
            }
        });

        // On launch, try the saved session first.
        let login = cx.new(|cx| Login::new(window, cx));
        login.update(cx, |login, cx| login.restore(window, cx));

        Self {
            _screen_events: Self::when_logged_in(&login, window, cx),
            screen: Screen::Login(login),
            _appearance,
            _activation,
        }
    }

    /// Switches to the workspace for a fresh session.
    fn show_workspace(&mut self, event: &LoggedIn, window: &mut Window, cx: &mut Context<Self>) {
        let (session, user, notice, cache) = (
            event.session.clone(),
            event.user.clone(),
            event.notice.clone(),
            event.cache.clone(),
        );
        let workspace = cx.new(|cx| Workspace::new(session, user, notice, cache, window, cx));
        if event.fresh {
            workspace.update(cx, |workspace, cx| workspace.check_two_factor_required(cx));
        }
        self._screen_events = cx.subscribe_in(
            &workspace,
            window,
            |this, _, event: &LoggedOut, window, cx| {
                // Its session is gone.
                crate::account_window::close(cx);
                this.show_login(event.notice.clone(), window, cx);
            },
        );
        self.screen = Screen::Workspace(workspace);
        cx.notify();
    }

    /// Switches to a fresh login form, with `notice` shown on it if given.
    fn show_login(
        &mut self,
        notice: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Logged out: nothing unread to show.
        dock::set_unread(0, cx);
        let login = cx.new(|cx| Login::new(window, cx));
        if let Some(notice) = notice {
            login.update(cx, |login, cx| login.show_error(notice, cx));
        }
        self._screen_events = Self::when_logged_in(&login, window, cx);
        self.screen = Screen::Login(login);
        cx.notify();
    }

    fn when_logged_in(
        login: &Entity<Login>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(login, window, |this, _, event: &LoggedIn, window, cx| {
            this.show_workspace(event, window, cx);
        })
    }
}

impl Render for Rockchat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let screen = match &self.screen {
            // The login screen fills the window (its card on the night sky)...
            Screen::Login(login) => login.clone().into_any_element(),
            // ...the workspace fills it.
            Screen::Workspace(workspace) => workspace.clone().into_any_element(),
        };

        div()
            .size_full()
            .font(fonts::ui(cx))
            // `Root` paints nothing, so the view paints the theme's colors itself.
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(screen)
    }
}

/// Opens the main window: at launch, and again from the tray.
pub(crate) fn open_main_window(cx: &mut App) {
    // Wraps our view in a `Root`, which hosts dialogs and notifications.
    let opening = open_window(WindowOptions::default(), cx, |window, cx| {
        cx.new(|cx| Rockchat::new(window, cx))
    });
    cx.spawn(async move |cx| {
        let (handle, _) = match opening.await {
            Ok(opened) => opened,
            Err(error) => {
                log::error!("couldn't open the main window: {error}");
                return;
            }
        };
        // Just updated: say so, once. Only now: notifications live in the
        // `Root`, which GPUI Kit makes after our view, so from inside
        // `Rockchat::new` there's none yet, and it panics.
        _ = cx.update_window(handle, |_, window, cx| updates::announce(window, cx));
    })
    .detach();
}

/// Starts the app: what `main.rs` does.
pub fn run() {
    // Problems are printed by default; `RUST_LOG=rockchat=debug` shows what
    // the app is doing too (where rooms and pictures come from, syncs...).
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("rockchat=info"))
        .init();
    // Just updated: the old version may still be quitting.
    updates::wait_for_previous();
    // Started to open a link (Linux: `rockchat <link>`, see `links`).
    #[cfg(target_os = "linux")]
    let links = links::in_arguments();
    // Already running: that copy shows its window (and opens the links),
    // and this one goes.
    #[cfg(target_os = "linux")]
    let instance = match instance::start(&links) {
        instance::Start::Shown => return,
        instance::Start::Alone(socket) => Some(socket),
        instance::Start::Unchecked => None,
    };
    // The icons GPUI Kit's components draw, and ours (see `icons.rs`).
    let app = gpui_kit::application().with_assets(icons::AppAssets);
    app.on_reopen(menus::reopened);
    // Links the OS hands over (macOS), from the start.
    let opened = links::listen(&app);
    app.run(move |cx| {
        // Sets up themes and component state; must run before any window opens.
        init(cx);
        // Quit only when we say. GPUI otherwise quits on Linux as soon as
        // the last window closes, as it does when Ctrl+W closes the window
        // to the tray; `menus::install` quits when the last window closes
        // and it didn't go to the tray.
        cx.set_quit_mode(QuitMode::Explicit);
        // Colour emoji wherever the system's fallback wouldn't find them.
        fonts::init(cx);
        // Code blocks get their colours off the main thread; this redraws.
        code_highlight::init(cx);
        // Ours after GPUI Kit's, so ours win where both bind a key.
        workspace::bind_keys(cx);
        // The menu bar, and Cmd+W, Cmd+Q and the like.
        menus::install(cx);
        notifications::on_click(cx);
        // Our colours, for when the window picks light or dark.
        theme::install(cx);
        // Light or dark, the text size and so on, as last chosen; and
        // how the app was left.
        settings::load(cx);
        cx.set_global(state::State::load());
        // Looks for a newer rockchat hourly, the first time an hour from now.
        updates::init(cx);

        open_main_window(cx);
        links::open_as_they_come(opened, cx);
        #[cfg(target_os = "linux")]
        {
            tray::start(cx);
            if let Some(socket) = instance {
                instance::listen(socket, cx);
            }
            links::check_handler(cx);
            for link in &links {
                links::open(link, cx);
            }
        }
        // To the front, with its menu bar: started from a terminal, the
        // terminal would otherwise stay the active app.
        cx.activate(true);
    });
}

/// A sandbox run (`examples/sandbox.rs`): the app against a server that
/// isn't your real one, keeping everything in `home` instead of your folders.
pub struct Sandbox {
    /// Where the run keeps its settings, cache and login, instead of yours.
    pub home: std::path::PathBuf,
}

/// Starts the app in a sandbox. Its login screen is filled in from
/// `ROCKCHAT_SERVER` and the rest, if the caller set them (see `Login::new`).
pub fn run_sandbox(sandbox: Sandbox) {
    paths::sandbox(sandbox.home);
    run();
}
