//! The signed-in part of the app: the room list on the left, the open room on the right.

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::sidebar::{Sidebar, SidebarFooter, SidebarMenu, SidebarMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::Session;
use rocketchat_api::room::RoomKind;
use rocketchat_api::user::User;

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

/// The room list, as far as we've got fetching it.
enum Rooms {
    Loading,
    /// Visible rooms only, most recently active first.
    Loaded(Vec<RoomEntry>),
    Failed(SharedString),
}

pub struct Workspace {
    session: Session,
    user: User,
    rooms: Rooms,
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
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            session,
            user,
            rooms: Rooms::Loading,
            open: None,
            notice,
            logging_out: false,
            _load_rooms: None,
            _log_out: None,
        };
        this.load_rooms(cx);
        this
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
    fn open(&mut self, room: RoomEntry, cx: &mut Context<Self>) {
        if self.open_id(cx).as_deref() == Some(room.id()) {
            return;
        }
        let session = self.session.clone();
        // Replacing the old view drops it, which cancels anything it was loading.
        self.open = Some(cx.new(|cx| RoomView::new(session, room, cx)));
        cx.notify();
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

        Sidebar::new("rooms")
            .child(SidebarMenu::new().children(items))
            .footer(
                SidebarFooter::new().child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(Label::new(format!("@{}", self.user.username)))
                        .child(
                            Button::new("log-out")
                                .ghost()
                                .label("Log out")
                                .loading(self.logging_out)
                                .on_click(cx.listener(|this, _, _, cx| this.log_out(cx))),
                        ),
                ),
            )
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
            .on_click(cx.listener(move |this, _, _, cx| this.open(entry.clone(), cx)))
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
