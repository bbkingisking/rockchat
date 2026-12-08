//! The open room: its messages, newest at the bottom.

use std::rc::Rc;

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::*;
use jiff::tz::TimeZone;
use rocketchat_api::Session;
use rocketchat_api::message::Message;

use crate::room_list::RoomEntry;
use crate::tokio_bridge;

/// How many messages to fetch at a time.
const PAGE: u32 = 50;

/// The room's messages, as far as we've got fetching them.
enum Messages {
    Loading,
    /// Oldest first, so the list can index them top to bottom. Shared with
    /// the list's row renderer, which can't borrow from `RoomView`.
    Loaded(Rc<Vec<Message>>),
    Failed(SharedString),
}

pub struct RoomView {
    session: Session,
    room: RoomEntry,
    messages: Messages,
    /// The scrolling list's state: which rows are measured, where it's
    /// scrolled to. Bottom-aligned, so it starts at the newest message.
    list: ListState,
    _load: Option<Task<()>>,
}

impl RoomView {
    pub fn new(session: Session, room: RoomEntry, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            session,
            room,
            messages: Messages::Loading,
            list: ListState::new(0, ListAlignment::Bottom, px(500.)),
            _load: None,
        };
        this.load(cx);
        this
    }

    pub fn room_id(&self) -> &str {
        self.room.id()
    }

    /// Fetches the latest messages (again).
    fn load(&mut self, cx: &mut Context<Self>) {
        self.messages = Messages::Loading;
        cx.notify();

        let session = self.session.clone();
        let room_id = self.room.id().to_owned();
        let kind = self.room.subscription.kind;
        self._load = Some(cx.spawn(async move |this, cx| {
            let result =
                tokio_bridge::run(async move { session.history(&room_id, kind, PAGE, None).await })
                    .await;

            _ = this.update(cx, |this, cx| {
                this.messages = match result {
                    Ok(mut messages) => {
                        // The server sends newest first; the list wants oldest first.
                        messages.reverse();
                        this.list.reset(messages.len());
                        Messages::Loaded(Rc::new(messages))
                    }
                    Err(error) => {
                        Messages::Failed(format!("Couldn't load messages: {error}").into())
                    }
                };
                cx.notify();
            });
        }));
    }
}

impl Render for RoomView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = div()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .font_weight(FontWeight::SEMIBOLD)
            .child(self.room.name().to_owned());

        let body = match &self.messages {
            Messages::Loading => centered(Label::new("Loading messages…")),
            Messages::Failed(error) => centered(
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
                        Button::new("retry-messages")
                            .primary()
                            .label("Retry")
                            .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                    ),
            ),
            Messages::Loaded(messages) if messages.is_empty() => {
                centered(Label::new("No messages yet"))
            }
            Messages::Loaded(messages) => {
                let messages = messages.clone();
                // Called only for the rows on screen (plus a margin), so a
                // long history costs nothing until it's scrolled to.
                list(self.list.clone(), move |index, _, cx| {
                    match messages.get(index) {
                        Some(message) => message_row(message, cx),
                        None => div().into_any_element(),
                    }
                })
                .flex_1()
                .into_any_element()
            }
        };

        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }
}

/// One message, plainly: who, when, what.
fn message_row(message: &Message, cx: &App) -> AnyElement {
    let author = message
        .author
        .name
        .clone()
        .unwrap_or_else(|| message.author.username.clone());
    let time = message
        .sent_at
        .to_zoned_datetime(TimeZone::system())
        .strftime("%b %-d, %H:%M")
        .to_string();

    div()
        .px_4()
        .py_1()
        .child(
            div()
                .flex()
                .gap_2()
                .items_baseline()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(author))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(time),
                ),
        )
        .child(message.text.clone())
        .into_any_element()
}

/// Something in the middle of the message area.
fn centered(content: impl IntoElement) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .child(content)
        .into_any_element()
}
