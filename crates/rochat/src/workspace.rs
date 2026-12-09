//! The signed-in part of the app: the room list on the left, the open room on the right.

use gpui_kit::assets::IconName;
use gpui_kit::base::actions::{SelectDown, SelectUp};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::label::Label;
use gpui_kit::component::sidebar::{Sidebar, SidebarFooter, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::*;
use rocketchat_api::realtime::{Event, MAX_RETRY_DELAY};
use rocketchat_api::room::RoomKind;
use rocketchat_api::user::User;
use rocketchat_api::{Events, Realtime, Session};

use crate::attachments::Attachments;
use crate::avatars::Avatars;
use crate::cache::{self, Cache};
use crate::presence::Online;
use crate::room_list::{self, Filter, RoomEntry};
use crate::room_view::{PasteFiles, RoomView};
use crate::saved_session::SavedSession;
use crate::tokio_bridge;

/// Emitted once the user has logged out; the workspace is done.
pub struct LoggedOut {
    /// Something that went wrong while logging out, worth telling the user.
    pub notice: Option<SharedString>,
}

impl EventEmitter<LoggedOut> for Workspace {}

/// Width of the room list.
const SIDEBAR_WIDTH: Pixels = px(256.);

/// Height of the bars along the top of the room list and the open room,
/// so their dividing lines meet.
pub const TOP_BAR_HEIGHT: Pixels = px(54.);

/// The room list, as far as we've got fetching it.
enum Rooms {
    Loading,
    /// Visible rooms only, most recently active first.
    Loaded(Vec<RoomEntry>),
    Failed(SharedString),
}

/// The first wait before trying to connect again; it doubles each time.
/// The corners of the sidebar's rows and tabs.
const ITEM_RADIUS: Pixels = px(6.);

const FIRST_RETRY_DELAY: Duration = Duration::from_secs(2);

/// The realtime connection, as far as we've got opening it.
enum Live {
    Connecting {
        _task: Task<()>,
    },
    /// Events flow in, and `_events` applies them as they come.
    Connected {
        /// Keeps the connection open; dropping the last handle closes it.
        realtime: Realtime,
        _events: Task<()>,
        link: Link,
    },
    /// Couldn't connect; trying again after a pause. Meanwhile the list
    /// works, it just doesn't update by itself.
    Waiting {
        _retry: Task<()>,
        error: SharedString,
    },
    /// The session ended; the connection is closed and stays closed.
    Ended,
}

/// Once connected: whether the connection is up right now. The library
/// reconnects by itself; this only follows what it reports.
enum Link {
    Up,
    Reconnecting,
}

actions!(
    workspace,
    [
        /// Opens the room finder.
        FindRoom,
        /// Takes the focus out of the composer, so keys like `/` are shortcuts.
        LeaveComposer,
        /// Puts the focus back in the composer.
        BackToComposer,
    ]
);

/// The workspace's shortcuts. Each applies where its context says: in the
/// workspace, while typing in the composer, or in the room finder's palette
/// (GPUI Kit's "Command"). Bound after GPUI Kit's own, so ours win ties.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(key_bindings());
}

/// Paste: Cmd+V on macOS, Ctrl+V elsewhere.
const PASTE_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-v"
} else {
    "ctrl-v"
};

/// Cmd+K on macOS, Ctrl+K elsewhere. (GPUI's `secondary-k` spelling only
/// works in keymap files, not in code: it panics here.)
const FIND_ROOM_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-k"
} else {
    "ctrl-k"
};

/// Apart from `bind_keys` so a test can check they all parse: a bad one
/// panics at start-up.
fn key_bindings() -> Vec<KeyBinding> {
    vec![
        // Works even while typing.
        KeyBinding::new(FIND_ROOM_KEY, FindRoom, Some("Workspace")),
        // Like vim: shortcuts when no text field has the focus...
        KeyBinding::new("/", FindRoom, Some("Workspace && !Input")),
        KeyBinding::new("i", BackToComposer, Some("Workspace && !Input")),
        // ...and Escape leaves the composer (once it has nothing of its own
        // to close, like a menu).
        KeyBinding::new("escape", LeaveComposer, Some("Composer")),
        // Pasting in the composer: a copied picture or files are attached;
        // text goes on to the composer's own paste.
        KeyBinding::new(PASTE_KEY, PasteFiles, Some("Composer > Input")),
        // Up and down in the finder, for vim and emacs hands too. Set on
        // its search field, where these keys would otherwise edit the text.
        KeyBinding::new("ctrl-j", SelectDown, Some("Command > Input")),
        KeyBinding::new("ctrl-k", SelectUp, Some("Command > Input")),
        KeyBinding::new("ctrl-n", SelectDown, Some("Command > Input")),
        KeyBinding::new("ctrl-p", SelectUp, Some("Command > Input")),
    ]
}

pub struct Workspace {
    session: Session,
    user: User,
    rooms: Rooms,
    /// Which rooms the sidebar shows, picked in its tabs.
    filter: Filter,
    live: Live,
    /// Everyone's pictures, fetched once for every room that shows them.
    avatars: Entity<Avatars>,
    /// Pictures and files sent in rooms, shared by every room opened.
    attachments: Entity<Attachments>,
    /// The open room, if any.
    open: Option<Entity<RoomView>>,
    /// A message for the user, e.g. from logging in.
    notice: Option<SharedString>,
    /// Logging out is in progress.
    logging_out: bool,
    /// Who's online, for the DM rows.
    online: Online,
    /// What's kept on disk between runs; shared with the avatars and rooms.
    cache: Rc<Cache>,
    /// Holds the focus when nothing inside does, so shortcuts still reach it.
    focus_handle: FocusHandle,
    /// The room finder's search field and selection; made the first time.
    finder: Option<Entity<CommandState>>,
    /// What the finder lists for what's typed, best first.
    found: Vec<RoomEntry>,
    _open_cache: Option<Task<()>>,
    _load_rooms: Option<Task<()>>,
    _load_presence: Option<Task<()>>,
    _log_out: Option<Task<()>>,
}

impl Workspace {
    pub fn new(
        session: Session,
        user: User,
        notice: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let live = Live::Connecting {
            _task: Self::go_live(session.clone(), FIRST_RETRY_DELAY, window, cx),
        };
        // Opens in the background; until then, everything comes from the network.
        let cache = Rc::new(Cache::default());
        let avatars = cx.new(|_| Avatars::new(session.clone(), cache.clone()));
        let attachments = cx.new(|_| Attachments::new(session.clone(), cache.clone()));
        let mut this = Self {
            session,
            user,
            rooms: Rooms::Loading,
            filter: Filter::All,
            live,
            avatars,
            attachments,
            open: None,
            notice,
            logging_out: false,
            online: Online::default(),
            cache,
            focus_handle: cx.focus_handle(),
            finder: None,
            found: Vec::new(),
            _open_cache: None,
            _load_rooms: None,
            _load_presence: None,
            _log_out: None,
        };
        this.load_rooms(cx);
        this._open_cache = Some(this.open_cache(cx));
        this
    }

    /// Opens the cache off the main thread (unlocking it takes a moment),
    /// then shows the stored room list if the fresh one isn't in yet.
    fn open_cache(&self, cx: &mut Context<Self>) -> Task<()> {
        let server = self.session.client().server().to_owned();
        let user_id = self.user.id.clone();
        let token = self.session.credentials().auth_token.clone();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move { cache::open(&server, &user_id, &token) })
                .await;
            _ = this.update(cx, |this, cx| match opened {
                Ok(opened) => {
                    this.cache.set(opened);
                    if let Rooms::Loading = this.rooms
                        && let Some(rooms) = this.cache.room_list()
                    {
                        log::debug!(
                            "showing {} rooms from the cache until the fresh list",
                            rooms.len()
                        );
                        this.rooms = Rooms::Loaded(rooms);
                        cx.notify();
                    }
                }
                Err(error) => log::warn!("no cache this time: {error}"),
            });
        })
    }

    /// Opens the realtime connection and follows the room list. If that
    /// fails, tries again after `retry_delay`, then twice as long, and so on.
    fn go_live(
        session: Session,
        retry_delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let attempt = session.clone();
            let result = tokio_bridge::run(async move {
                let (realtime, events) = Realtime::connect(&attempt).await?;
                realtime.subscribe_room_list().await?;
                // Without it the app still works, just with no green @s.
                if let Err(error) = realtime.subscribe_presence().await {
                    log::warn!("couldn't follow who's online: {error}");
                }
                Ok::<_, rocketchat_api::Error>((realtime, events))
            })
            .await;

            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((realtime, events)) => {
                        // The open room may have been waiting for this.
                        if let Some(view) = &this.open {
                            view.update(cx, |view, cx| view.connected(&realtime, cx));
                        }
                        this.live = Live::Connected {
                            realtime,
                            _events: Self::read_events(events, window, cx),
                            link: Link::Up,
                        };
                        // After subscribing, so no change falls in between.
                        this.load_presence(cx);
                    }
                    Err(error) if error.is_logged_out() => return this.session_ended(cx),
                    Err(error) => {
                        this.live = Live::Waiting {
                            _retry: Self::retry_later(session, retry_delay, window, cx),
                            error: error.to_string().into(),
                        };
                    }
                }
                cx.notify();
            });
        })
    }

    /// Waits `delay`, then connects again (with a longer delay for next time).
    fn retry_later(
        session: Session,
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            _ = this.update_in(cx, |this, window, cx| {
                let next = (delay * 2).min(MAX_RETRY_DELAY);
                this.live = Live::Connecting {
                    _task: Self::go_live(session, next, window, cx),
                };
                cx.notify();
            });
        })
    }

    /// Hands each realtime event to [`Self::on_event`], until the
    /// connection closes or the workspace goes away.
    fn read_events(mut events: Events, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            // No tokio bridge needed: the library promises `next` works
            // from any executor.
            while let Some(event) = events.next().await {
                if this
                    .update_in(cx, |this, window, cx| this.on_event(event, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn on_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        // Messages are for the open room; it may be the only room following.
        match event {
            Event::ConnectionLost { .. } => return self.set_link(Link::Reconnecting, cx),
            Event::Reconnected => {
                self.set_link(Link::Up, cx);
                // Whatever happened while we were away was missed: fetch it.
                self.refresh_rooms(cx);
                self.load_presence(cx);
                if let Some(view) = &self.open {
                    view.update(cx, |view, cx| view.catch_up(cx));
                }
                return;
            }
            // The token no longer works (e.g. revoked); the library has given up.
            Event::Stopped { .. } => return self.session_ended(cx),
            Event::Message(message) => {
                if let Some(view) = self.open_view(&message.room_id, cx) {
                    view.update(cx, |view, cx| view.on_message(message, window, cx));
                }
                return;
            }
            Event::UserStatus(presence) => {
                // Many a minute on a big server; redraw only when someone
                // came online or left it.
                if self.online.apply(presence) {
                    cx.notify();
                }
                return;
            }
            Event::MessageDeleted {
                room_id,
                message_id,
            } => {
                if let Some(view) = self.open_view(&room_id, cx) {
                    view.update(cx, |view, cx| view.on_message_deleted(&message_id, cx));
                }
                return;
            }
            _ => {}
        }

        // Until the list has loaded there's nothing to update; what the
        // load brings is at least as new.
        let Rooms::Loaded(entries) = &mut self.rooms else {
            return;
        };
        match event {
            Event::SubscriptionChanged(subscription) => {
                room_list::apply_subscription(entries, subscription)
            }
            Event::RoomChanged(room) => room_list::apply_room(entries, &room),
            Event::SubscriptionRemoved { room_id } | Event::RoomRemoved { room_id } => {
                room_list::remove(entries, &room_id)
            }
            _ => return,
        }
        cx.notify();
    }

    fn set_link(&mut self, to: Link, cx: &mut Context<Self>) {
        if let Live::Connected { link, .. } = &mut self.live {
            *link = to;
            cx.notify();
        }
    }

    /// Fetches the room list (again), showing "Loading rooms…" meanwhile.
    fn load_rooms(&mut self, cx: &mut Context<Self>) {
        self.rooms = Rooms::Loading;
        cx.notify();
        self.refresh_rooms(cx);
    }

    /// Fetches who's online. Failing is fine: the DM rows just stay grey.
    fn load_presence(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        self._load_presence = Some(cx.spawn(async move |this, cx| {
            let result = tokio_bridge::run(async move { session.presence().await }).await;
            _ = this.update(cx, |this, cx| match result {
                Ok(everyone) => {
                    log::debug!("presence from the server: {} people around", everyone.len());
                    this.online.replace(everyone);
                    cx.notify();
                }
                Err(error) => log::warn!("couldn't fetch who's online: {error}"),
            });
        }));
    }

    /// Fetches the room list again; the list shown stays until the new one
    /// is in, and stays if fetching fails.
    fn refresh_rooms(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        self._load_rooms = Some(cx.spawn(async move |this, cx| {
            // Both at once: the names and counts, and the last-message times.
            let result = tokio_bridge::run(async move {
                tokio::try_join!(session.subscriptions(), session.rooms())
            })
            .await;

            _ = this.update(cx, |this, cx| {
                match result {
                    Ok((subscriptions, rooms)) => {
                        let rooms = room_list::build(subscriptions, &rooms);
                        log::debug!("fresh room list from the server: {} rooms", rooms.len());
                        this.cache.save_room_list(&rooms);
                        this.rooms = Rooms::Loaded(rooms);
                    }
                    Err(error) if error.is_logged_out() => return this.session_ended(cx),
                    Err(error) => match this.rooms {
                        Rooms::Loaded(_) => log::warn!("couldn't refresh the rooms: {error}"),
                        Rooms::Loading | Rooms::Failed(_) => {
                            this.rooms =
                                Rooms::Failed(format!("Couldn't load rooms: {error}").into());
                        }
                    },
                }
                cx.notify();
            });
        }));
    }

    /// Opens `room` on the right, unless it's open already.
    fn open(&mut self, room: RoomEntry, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_id(cx).as_deref() == Some(room.id()) {
            return;
        }
        let session = self.session.clone();
        let realtime = match &self.live {
            Live::Connected { realtime, .. } => Some(realtime.clone()),
            Live::Connecting { .. } | Live::Waiting { .. } | Live::Ended => None,
        };
        // Replacing the old view drops it, which cancels anything it was
        // loading and stops following its room.
        self.open = Some(cx.new(|cx| {
            RoomView::new(
                session,
                realtime,
                self.cache.clone(),
                self.avatars.clone(),
                self.attachments.clone(),
                self.user.id.clone(),
                room,
                window,
                cx,
            )
        }));
        cx.notify();
    }

    /// The open room's view, if `room_id` is the open room.
    /// Opens the room finder: GPUI Kit's command palette in a dialog,
    /// listing what `room_list::find` matches. Enter opens the room, Escape
    /// clears what's typed, then closes it.
    fn find_room(&mut self, _: &FindRoom, window: &mut Window, cx: &mut Context<Self>) {
        let Rooms::Loaded(rooms) = &self.rooms else {
            return;
        };
        if window.has_active_dialog(cx) {
            return;
        }
        self.found = rooms.clone();
        let state = self
            .finder
            .get_or_insert_with(|| cx.new(|cx| CommandState::new(window, cx)))
            .clone();
        // Starts empty each time.
        state.update(cx, |state, cx| state.set_query("", window, cx));
        let this = cx.entity().downgrade();
        // Built again on every frame the dialog shows, from what's found now.
        window.open_dialog(cx, move |dialog, _, _| {
            let state = state.clone();
            let this = this.clone();
            dialog
                .close_button(false)
                .p_0()
                // Dialogs are at least 6 rem tall; the finder fits its rows,
                // or one row leaves a gap below it.
                .min_h_0()
                .w(px(480.))
                .content(move |content, _, cx| {
                    let Some(workspace) = this.upgrade() else {
                        return content;
                    };
                    let items: Vec<CommandItem> = workspace
                        .read(cx)
                        .found
                        .iter()
                        .map(|room| {
                            CommandItem::new()
                                .label(room.name().to_owned())
                                .icon(Icon::new(kind_icon(room.subscription.kind)))
                        })
                        .collect();
                    let on_query = this.clone();
                    let on_confirm = this.clone();
                    content.child(
                        Command::new(&state)
                            .bordered(false)
                            // We match (and rank) ourselves.
                            .filterable(false)
                            .placeholder("Go to a room…")
                            .items(items)
                            .on_query(move |query, window, cx| {
                                _ = on_query.update(cx, |this, cx| {
                                    this.search(query);
                                    cx.notify();
                                });
                                // The dialog belongs to the window's root.
                                window.refresh();
                            })
                            .on_confirm(move |index, window, cx| {
                                window.close_dialog(cx);
                                _ = on_confirm
                                    .update(cx, |this, cx| this.go_to_found(index.row, window, cx));
                            })
                            .empty(|_, _, cx| {
                                div()
                                    .p_4()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("No rooms match")
                            }),
                    )
                })
        });
    }

    fn search(&mut self, query: &str) {
        if let Rooms::Loaded(rooms) = &self.rooms {
            self.found = room_list::find(rooms, query);
        }
    }

    /// Opens what the finder listed at `row`, showing all rooms if the
    /// current tab would hide it, ready to type.
    fn go_to_found(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.found.get(row).cloned() else {
            return;
        };
        if !self.filter.shows(&room) {
            self.filter = Filter::All;
        }
        self.open(room, window, cx);
        self.back_to_composer(&BackToComposer, window, cx);
        cx.notify();
    }

    fn leave_composer(&mut self, _: &LeaveComposer, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn back_to_composer(
        &mut self,
        _: &BackToComposer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = &self.open {
            view.update(cx, |view, cx| view.focus_composer(window, cx));
        }
    }

    fn open_view(&self, room_id: &str, cx: &App) -> Option<Entity<RoomView>> {
        self.open
            .clone()
            .filter(|view| view.read(cx).room_id() == room_id)
    }

    /// The open room's ID.
    fn open_id(&self, cx: &App) -> Option<String> {
        self.open
            .as_ref()
            .map(|view| view.read(cx).room_id().to_owned())
    }

    /// The server no longer accepts our login (it was revoked, or expired):
    /// forgets the saved session and goes back to the login screen.
    fn session_ended(&mut self, cx: &mut Context<Self>) {
        if self.logging_out {
            return;
        }
        self.logging_out = true;
        // Close the connection, if any; nothing more is coming.
        self.live = Live::Ended;

        let server = self.session.client().server().to_owned();
        self._log_out = Some(cx.spawn(async move |this, cx| {
            let forgotten = cx
                .background_spawn(async move { SavedSession::delete(&server) })
                .await;
            let mut notice = "Your session has ended. Please log in again.".to_owned();
            if let Err(error) = forgotten {
                notice.push_str(&format!(" (Couldn't remove the saved login: {error})"));
            }
            _ = this.update(cx, |_, cx| {
                cx.emit(LoggedOut {
                    notice: Some(notice.into()),
                });
            });
        }));
    }

    /// Logs out on the server and forgets the saved session, then emits [`LoggedOut`].
    fn log_out(&mut self, cx: &mut Context<Self>) {
        if self.logging_out {
            return;
        }
        self.logging_out = true;
        cx.notify();

        let session = self.session.clone();
        let server = session.client().server().to_owned();
        // Closed now, so nothing more is written; deleted below.
        let cache = self.cache.take_for_deletion();
        self._log_out = Some(cx.spawn(async move |this, cx| {
            if let Some(cache) = cache {
                cx.background_spawn(async move { cache.run() }).await;
            }
            let on_server = tokio_bridge::run(async move { session.logout().await }).await;
            let on_device = cx
                .background_spawn(async move { SavedSession::delete(&server) })
                .await;

            // Log out here even if something failed; just say what.
            let notice = match (on_server, on_device) {
                (Err(error), _) => Some(format!("Couldn't log out on the server: {error}")),
                (_, Err(error)) => Some(format!("Couldn't remove the saved login: {error}")),
                _ => None,
            };
            _ = this.update(cx, |_, cx| {
                cx.emit(LoggedOut {
                    notice: notice.map(Into::into),
                });
            });
        }));
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rooms: &[RoomEntry] = match &self.rooms {
            Rooms::Loaded(rooms) => rooms,
            Rooms::Loading | Rooms::Failed(_) => &[],
        };
        let open_id = self.open_id(cx);
        let filters = room_list::filters(rooms);
        // A kind whose last room went shows all again.
        let filter = if filters.contains(&self.filter) {
            self.filter
        } else {
            Filter::All
        };
        let items: Vec<SidebarMenuItem> = rooms
            .iter()
            .filter(|room| filter.shows(room))
            .map(|room| self.room_item(room, open_id.as_deref() == Some(room.id()), cx))
            .collect();

        let sidebar = Sidebar::new("rooms")
            .w(SIDEBAR_WIDTH)
            .header(self.tabs(&filters, filter, cx))
            .child(SidebarMenu::new().children(items))
            .footer(
                SidebarFooter::new().child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(Label::new(format!("@{}", self.user.username)))
                                .children(self.live_status().map(|status| {
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(status)
                                })),
                        )
                        .child(
                            Button::new("log-out")
                                .ghost()
                                .label("Log out")
                                .loading(self.logging_out)
                                .on_click(cx.listener(|this, _, _, cx| this.log_out(cx))),
                        ),
                ),
            );

        // The server's name on top, in a bar as tall as the open room's.
        let server = self.session.client().server();
        let server = server
            .split_once("://")
            .map_or(server, |(_, host)| host)
            .trim_end_matches('/')
            .to_owned();
        let top_bar = div()
            .w(SIDEBAR_WIDTH)
            .h(TOP_BAR_HEIGHT)
            .flex_none()
            .flex()
            .items_center()
            .px_3()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_b_1()
            .border_color(cx.theme().sidebar_border)
            .font_weight(FontWeight::SEMIBOLD)
            .child(server);

        div()
            .h_full()
            .flex()
            .flex_col()
            .child(top_bar)
            // The sidebar takes the full height of its parent: this one, below the bar.
            .child(div().flex_1().min_h_0().child(sidebar))
    }

    /// The bar of tabs above the room list: all rooms, then one per sort
    /// there are rooms of, as icons. A rounded box like the composer's, as wide as the rooms.
    fn tabs(
        &self,
        filters: &[Filter],
        current: Filter,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rooms: &[RoomEntry] = match &self.rooms {
            Rooms::Loaded(rooms) => rooms,
            Rooms::Loading | Rooms::Failed(_) => &[],
        };
        let theme = cx.theme();
        let tabs = filters.iter().map(|&filter| {
            let (icon, name) = match filter {
                Filter::All => (IconName::Asterisk, "All rooms"),
                Filter::Channels => (IconName::Hash, "Channels"),
                Filter::Direct => (kind_icon(RoomKind::Direct), "Direct messages"),
                Filter::Livechat => (kind_icon(RoomKind::Livechat), "Omnichannel"),
                Filter::Other => (kind_icon(RoomKind::Unknown), "Other rooms"),
            };
            let selected = filter == current;
            // The current tab's rows show their own dots.
            let news = !selected && filter.has_news(rooms);
            div()
                .id(SharedString::from(name))
                .flex_1()
                .h_7()
                .flex()
                .items_center()
                .justify_center()
                .rounded(ITEM_RADIUS)
                .cursor_pointer()
                .when(selected, |tab| tab.bg(theme.secondary_active))
                .when(!selected, |tab| {
                    tab.hover(|tab| tab.bg(theme.secondary_hover))
                })
                .child(
                    div()
                        .relative()
                        .child(Icon::new(icon).text_color(if selected {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        }))
                        // On the icon's top-right corner, like an app badge.
                        .when(news, |icon| {
                            icon.child(
                                div()
                                    .absolute()
                                    .top(px(-3.))
                                    .right(px(-4.))
                                    // As big as the rows' dots.
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(theme.primary),
                            )
                        }),
                )
                .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter = filter;
                    cx.notify();
                }))
        });
        div()
            .w_full()
            // 16 px from the top bar, as the composer is from the window's
            // bottom, and from the first room, as the last message is from
            // the composer: with the sidebar's own 12 px above and below.
            .my_1()
            .p(px(2.))
            .flex()
            .gap(px(2.))
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.input)
            .rounded(px(8.))
            .children(tabs)
    }

    fn room_item(&self, room: &RoomEntry, open: bool, cx: &mut Context<Self>) -> SidebarMenuItem {
        let room_id = room.id().to_owned();
        let entry = room.clone();
        let news = room.has_news();

        let kind = room.subscription.kind;
        // A DM's @ turns green while the other person is online.
        let online = kind == RoomKind::Direct
            && self
                .online
                .in_direct(&room.subscription.name, &self.user.username);
        let icon =
            Icon::new(kind_icon(kind)).when(online, |icon| icon.text_color(cx.theme().green));

        SidebarMenuItem::new(room.name().to_owned())
            .icon(icon)
            // As round as the tabs above: the default 8 px looks rounder on
            // a short row than on the composer's tall box.
            .rounded(ITEM_RADIUS)
            // A stable ID keeps keyboard focus on the right room when the list changes.
            .id(SharedString::from(room_id.clone()))
            .active(open)
            .when(news, |item| {
                item.label_style(StyleRefinement::default().font_weight(FontWeight::BOLD))
            })
            .when(news, |item| item.suffix(|_, cx| news_dot(cx)))
            .on_click(cx.listener(move |this, _, window, cx| this.open(entry.clone(), window, cx)))
    }

    /// A word on the realtime connection, unless all is well.
    fn live_status(&self) -> Option<SharedString> {
        match &self.live {
            Live::Connecting { .. } => Some("Connecting…".into()),
            Live::Connected { link: Link::Up, .. } => None,
            Live::Connected {
                link: Link::Reconnecting,
                ..
            } => Some("Reconnecting…".into()),
            Live::Waiting { error, .. } => Some(format!("Not live ({error}), retrying…").into()),
            Live::Ended => Some("Session ended".into()),
        }
    }

    /// The right-hand side: the open room, or what's going on with the list.
    fn main_area(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match (&self.rooms, &self.open) {
            (_, Some(view)) => view.clone().into_any_element(),
            (Rooms::Loading, None) => centered(Label::new("Loading rooms…")),
            (Rooms::Failed(error), None) => centered(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_color(cx.theme().danger)
                            .child(Label::new(error.clone())),
                    )
                    .child(
                        Button::new("retry-rooms")
                            .primary()
                            .label("Retry")
                            .on_click(cx.listener(|this, _, _, cx| this.load_rooms(cx))),
                    ),
            ),
            (Rooms::Loaded(_), None) => centered(Label::new("Select a room")),
        };

        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .children(self.notice.clone().map(|notice| {
                div()
                    .px_4()
                    .py_2()
                    .text_color(cx.theme().danger)
                    .child(Label::new(notice))
            }))
            .child(content)
    }
}

/// Something in the middle of the main area.
fn centered(content: impl IntoElement) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .child(content)
        .into_any_element()
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::find_room))
            .on_action(cx.listener(Self::leave_composer))
            .on_action(cx.listener(Self::back_to_composer))
            .size_full()
            .flex()
            .child(self.sidebar(cx))
            .child(self.main_area(cx))
    }
}

/// What kind of room it is, at a glance: `#` for a public channel, a
/// padlock for a private group, `@` for a direct message.
fn kind_icon(kind: RoomKind) -> IconName {
    match kind {
        // Public or private: told apart elsewhere, not in the sidebar.
        RoomKind::Channel | RoomKind::Group => IconName::Hash,
        RoomKind::Direct => IconName::AtSign,
        RoomKind::Livechat => IconName::Headset,
        // A kind the library doesn't know.
        RoomKind::Unknown => IconName::MessageCircle,
    }
}

/// A dot: something unread. Never a count: the server counts some rooms
/// and not others (on ours, DMs but not groups), and how many matters less
/// than whether.
fn news_dot(cx: &App) -> AnyElement {
    div()
        .flex_none()
        .size(px(8.))
        .rounded_full()
        .bg(cx.theme().primary)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #[test]
    fn key_bindings_parse() {
        assert!(!super::key_bindings().is_empty());
    }
}
