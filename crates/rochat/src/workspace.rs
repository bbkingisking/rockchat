//! The signed-in part of the app: the room list on the left, the open room on the right.

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::sidebar::{Sidebar, SidebarFooter, SidebarMenu, SidebarMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::realtime::Event;
use rocketchat_api::room::RoomKind;
use rocketchat_api::user::User;
use rocketchat_api::{Events, Realtime, Session};

use crate::room_list::{self, RoomEntry};
use crate::room_view::RoomView;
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
    },
    /// The list still works, just doesn't update by itself.
    Failed(SharedString),
}

pub struct Workspace {
    session: Session,
    user: User,
    rooms: Rooms,
    live: Live,
    /// The open room, if any.
    open: Option<Entity<RoomView>>,
    /// A message for the user, e.g. from logging in.
    notice: Option<SharedString>,
    /// Logging out is in progress.
    logging_out: bool,
    _load_rooms: Option<Task<()>>,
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
            _task: Self::go_live(session.clone(), window, cx),
        };
        let mut this = Self {
            session,
            user,
            rooms: Rooms::Loading,
            live,
            open: None,
            notice,
            logging_out: false,
            _load_rooms: None,
            _log_out: None,
        };
        this.load_rooms(cx);
        this
    }

    /// Opens the realtime connection and follows the room list.
    fn go_live(session: Session, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let result = tokio_bridge::run(async move {
                let (realtime, events) = Realtime::connect(&session).await?;
                realtime.subscribe_room_list().await?;
                Ok::<_, rocketchat_api::Error>((realtime, events))
            })
            .await;

            _ = this.update_in(cx, |this, window, cx| {
                this.live = match result {
                    Ok((realtime, events)) => Live::Connected {
                        realtime,
                        _events: Self::read_events(events, window, cx),
                    },
                    Err(error) => Live::Failed(format!("Not live: {error}").into()),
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
            Event::Message(message) => {
                if let Some(view) = self.open_view(&message.room_id, cx) {
                    view.update(cx, |view, cx| view.on_message(message, window, cx));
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
            // Connection trouble comes in step 3c.
            _ => return,
        }
        cx.notify();
    }

    /// Fetches the room list (again).
    fn load_rooms(&mut self, cx: &mut Context<Self>) {
        self.rooms = Rooms::Loading;
        cx.notify();

        let session = self.session.clone();
        self._load_rooms = Some(cx.spawn(async move |this, cx| {
            // Both at once: the names and counts, and the last-message times.
            let result = tokio_bridge::run(async move {
                tokio::try_join!(session.subscriptions(), session.rooms())
            })
            .await;

            _ = this.update(cx, |this, cx| {
                this.rooms = match result {
                    Ok((subscriptions, rooms)) => {
                        Rooms::Loaded(room_list::build(subscriptions, &rooms))
                    }
                    Err(error) => Rooms::Failed(format!("Couldn't load rooms: {error}").into()),
                };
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
            Live::Connecting { .. } | Live::Failed(_) => None,
        };
        // Replacing the old view drops it, which cancels anything it was
        // loading and stops following its room.
        self.open =
            Some(cx.new(|cx| {
                RoomView::new(session, realtime, self.user.id.clone(), room, window, cx)
            }));
        cx.notify();
    }

    /// The open room's view, if `room_id` is the open room.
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

    /// Logs out on the server and forgets the saved session, then emits [`LoggedOut`].
    fn log_out(&mut self, cx: &mut Context<Self>) {
        if self.logging_out {
            return;
        }
        self.logging_out = true;
        cx.notify();

        let session = self.session.clone();
        let server = session.client().server().to_owned();
        self._log_out = Some(cx.spawn(async move |this, cx| {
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
        let items: Vec<SidebarMenuItem> = rooms
            .iter()
            .map(|room| self.room_item(room, open_id.as_deref() == Some(room.id()), cx))
            .collect();

        let sidebar = Sidebar::new("rooms")
            .w(SIDEBAR_WIDTH)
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

    fn room_item(&self, room: &RoomEntry, open: bool, cx: &mut Context<Self>) -> SidebarMenuItem {
        let room_id = room.id().to_owned();
        let entry = room.clone();
        let unread = room.subscription.unread as usize;
        let news = room.has_news();

        SidebarMenuItem::new(room.name().to_owned())
            .icon(kind_icon(room.subscription.kind))
            // A stable ID keeps keyboard focus on the right room when the list changes.
            .id(SharedString::from(room_id.clone()))
            .active(open)
            .when(news, |item| {
                item.label_style(StyleRefinement::default().font_weight(FontWeight::BOLD))
            })
            // The server's count if it has one; otherwise just a dot.
            .when(unread > 0, |item| {
                item.suffix(move |_, cx| count_pill(unread, cx))
            })
            .when(news && unread == 0, |item| {
                item.suffix(|_, cx| news_dot(cx))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open(entry.clone(), window, cx)))
    }

    /// A word on the realtime connection, unless all is well.
    fn live_status(&self) -> Option<SharedString> {
        match &self.live {
            Live::Connecting { .. } => Some("Connecting…".into()),
            Live::Connected { .. } => None,
            Live::Failed(error) => Some(error.clone()),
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
        RoomKind::Channel => IconName::Hash,
        RoomKind::Group => IconName::Lock,
        RoomKind::Direct => IconName::AtSign,
        RoomKind::Livechat => IconName::Headset,
        // A kind the library doesn't know.
        RoomKind::Unknown => IconName::MessageCircle,
    }
}

/// A small pill with a number, for unread counts. Adapted from Quill's
/// `folder_badge_pill` (references/quill/src/ui/folder_tabs.rs, MIT).
fn count_pill(count: usize, cx: &App) -> AnyElement {
    let label = if count > 999 {
        format!("{}K", count / 1000)
    } else {
        count.to_string()
    };
    div()
        .flex_none()
        .h(px(16.))
        .min_w(px(16.))
        .px(px(4.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(cx.theme().primary)
        .text_color(cx.theme().primary_foreground)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
        .into_any_element()
}

/// A dot: something new, but the server doesn't say how much.
fn news_dot(cx: &App) -> AnyElement {
    div()
        .flex_none()
        .size(px(8.))
        .rounded_full()
        .bg(cx.theme().primary)
        .into_any_element()
}
