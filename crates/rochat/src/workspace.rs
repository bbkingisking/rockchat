//! The signed-in part of the app: the room list on the left, the open room on the right.

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::badge::Badge;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::sidebar::{
    Sidebar, SidebarFooter, SidebarGroup, SidebarMenu, SidebarMenuItem,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::Session;
use rocketchat_api::room::{RoomKind, Subscription};
use rocketchat_api::user::User;

use crate::saved_session::SavedSession;
use crate::tokio_bridge;

/// Emitted once the user has logged out; the workspace is done.
pub struct LoggedOut {
    /// Something that went wrong while logging out, worth telling the user.
    pub notice: Option<SharedString>,
}

impl EventEmitter<LoggedOut> for Workspace {}

/// The sidebar's groups, in order. Groups with no rooms aren't shown.
const GROUPS: [(RoomKind, &str); 5] = [
    (RoomKind::Channel, "Channels"),
    (RoomKind::Group, "Groups"),
    (RoomKind::Direct, "Direct messages"),
    (RoomKind::Livechat, "Livechat"),
    (RoomKind::Unknown, "Other"),
];

/// The room list, as far as we've got fetching it.
enum Rooms {
    Loading,
    /// Visible rooms only, sorted by name.
    Loaded(Vec<Subscription>),
    Failed(SharedString),
}

pub struct Workspace {
    session: Session,
    user: User,
    rooms: Rooms,
    /// The open room's ID.
    selected: Option<String>,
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
            selected: None,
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
            let result = tokio_bridge::run(async move { session.subscriptions().await }).await;

            _ = this.update(cx, |this, cx| {
                this.rooms = match result {
                    Ok(mut rooms) => {
                        // Hidden rooms stay hidden, as in Rocket.Chat itself.
                        rooms.retain(|room| room.open);
                        // Alphabetical for now; by recent activity once we have timestamps.
                        rooms.sort_by_cached_key(|room| room.display_name().to_lowercase());
                        Rooms::Loaded(rooms)
                    }
                    Err(error) => Rooms::Failed(format!("Couldn't load rooms: {error}").into()),
                };
                cx.notify();
            });
        }));
    }

    fn select(&mut self, room_id: String, cx: &mut Context<Self>) {
        self.selected = Some(room_id);
        cx.notify();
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
        let rooms: &[Subscription] = match &self.rooms {
            Rooms::Loaded(rooms) => rooms,
            Rooms::Loading | Rooms::Failed(_) => &[],
        };

        let groups = GROUPS.into_iter().filter_map(|(kind, label)| {
            let items: Vec<_> = rooms
                .iter()
                .filter(|room| room.kind == kind)
                .map(|room| self.room_item(room, cx))
                .collect();
            (!items.is_empty())
                .then(|| SidebarGroup::new(label).child(SidebarMenu::new().children(items)))
        });

        Sidebar::new("rooms").children(groups).footer(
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

    fn room_item(&self, room: &Subscription, cx: &mut Context<Self>) -> SidebarMenuItem {
        let room_id = room.room_id.clone();
        let unread = room.unread as usize;

        SidebarMenuItem::new(room.display_name().to_owned())
            // A stable ID keeps keyboard focus on the right room when the list changes.
            .id(SharedString::from(room.room_id.clone()))
            .active(self.selected.as_ref() == Some(&room.room_id))
            .when(unread > 0, |item| {
                item.suffix(move |_, _| Badge::new().count(unread))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select(room_id.clone(), cx)))
    }

    /// The right-hand side: the open room, or what's going on with the list.
    fn main_area(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.rooms {
            Rooms::Loading => Label::new("Loading rooms…").into_any_element(),
            Rooms::Failed(error) => div()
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
                )
                .into_any_element(),
            Rooms::Loaded(rooms) => {
                let open = self
                    .selected
                    .as_ref()
                    .and_then(|id| rooms.iter().find(|room| &room.room_id == id));
                match open {
                    Some(room) => Label::new(room.display_name().to_owned()).into_any_element(),
                    None => Label::new("Select a room").into_any_element(),
                }
            }
        };

        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .child(content)
            .children(self.notice.clone().map(|notice| {
                div()
                    .text_color(cx.theme().danger)
                    .child(Label::new(notice))
            }))
    }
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
