//! The open room: its messages, newest at the bottom, older ones fetched
//! as you scroll up, new ones arriving live; and the box to write in.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{
    Button, ButtonCustomVariant, ButtonVariant, ButtonVariants as _,
};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{
    Input, InputEvent, InputState, MoveToEnd, Textarea, TextareaState,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use rocketchat_api::attachment::{Attachment, FileMessage};
use rocketchat_api::message::{self, Message};
use rocketchat_api::room::RoomKind;
use rocketchat_api::user::UserStatus;
use rocketchat_api::{Realtime, Session};

use crate::attachments::{self, Attachments};
use crate::avatars::Avatars;
use crate::cache::Cache;
use crate::emoji::CustomEmojis;
use crate::emoji_picker::EmojiPicker;
use crate::find;
use crate::formatting;
use crate::overrides::{Overrides, Subject};
use crate::previews::Previews;
use crate::reactions::{self, AllReactions};
use crate::room_list::RoomEntry;
use crate::scrolling;
use crate::settings::Settings;
use crate::theme;
use crate::timeline::{self, Body, Place};
use crate::tokio_bridge;
use crate::uploads::{self, Pending};
use crate::workspace::{TOP_BAR_HEIGHT, kind_icon};
use serde_json::json;

actions!(
    room_view,
    [
        /// Cmd+V in the composer: attaches a copied picture or files, or
        /// else pastes text as usual.
        PasteFiles,
        /// Up in an empty composer: edits your newest message, or else
        /// moves the cursor up as usual.
        EditLastMessage,
        /// Escape in the find bar: closes it.
        CloseFind,
    ]
);

/// Bubbles' corners, and their tails' size.
const BUBBLE_RADIUS: Pixels = px(12.);
const TAIL_WIDTH: Pixels = px(12.);
const TAIL_HEIGHT: Pixels = px(12.);

/// The size of people's pictures beside their messages.
const AVATAR_SIZE: Pixels = px(36.);

/// Message text's line height, relative to the font size: 22 px lines for
/// 14 px text, as in whochats.
const LINE_HEIGHT: f32 = 1.57;

/// A button in the composer: an icon that's lit on hover as the sidebar's
/// tabs are. (A ghost button's hover is the accent, which in our theme is
/// the composer's own grey, so it wouldn't show.)
fn composer_button(id: &'static str, icon: IconName, cx: &App) -> Button {
    let theme = cx.theme();
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(theme.muted_foreground)
                .hover(theme.secondary_hover)
                .active(theme.secondary_active),
        )
        .icon(Icon::new(icon).text_color(theme.muted_foreground))
}

/// The composer's height with one line of text, as in Cinny.
const COMPOSER_HEIGHT: Pixels = px(48.);

/// The send button's height (GPUI Kit's medium size).
const BUTTON_HEIGHT: Pixels = px(32.);

/// What a textarea puts around its own text: 10 px sideways, 8 px above and
/// below; and its line height, relative to the font size (GPUI Kit's).
const TEXTAREA_PADDING_X: Pixels = px(10.);
const TEXTAREA_PADDING_Y: Pixels = px(8.);
const TEXTAREA_LINE_HEIGHT: f32 = 1.25;

/// How many messages to fetch at a time.
pub const PAGE: u32 = 50;
/// How many older pages going to a quoted message loads before giving up.
/// The widest a bubble gets: about 75 characters of text a line, past
/// which lines are hard to read. Narrow rooms wrap sooner (see `bubble_row`).
const BUBBLE_MAX_WIDTH: Pixels = px(600.);
const SEEK_PAGES: usize = 40;
/// The most replies fetched for one thread.
const THREAD_PAGE: usize = 100;
/// How long a message of yours goes unanswered before it says "Sending…":
/// long enough that a quick server never makes it flash.
const SENDING_AFTER: Duration = Duration::from_secs(1);
/// How long the "Jump to present" tab takes to rise out of the composer,
/// and to sink back in.
const TAB_SLIDE: Duration = Duration::from_millis(160);
/// How long typing in the find bar pauses before the server's asked.
const FIND_PAUSE: Duration = Duration::from_millis(300);
/// The most matches the find bar asks for. Past these, it says "100+".
const FIND_LIMIT: usize = 100;
/// How long a message jumped to stays outlined.
const FLASH: Duration = Duration::from_millis(1200);
/// A sideways swipe on a bubble: how far it goes before it counts as one,
/// how far to replying, and the most a bubble follows the fingers.
const SWIPE_DECIDE: f32 = 8.;
const SWIPE_REPLY: f32 = 48.;
const SWIPE_MAX: f32 = 72.;

/// A trackpad gesture on a bubble, from its start: sideways (a reply) or
/// not (the list scrolls), decided once it's gone `SWIPE_DECIDE`.
struct Swipe {
    message_id: String,
    dx: f32,
    dy: f32,
    sideways: Option<bool>,
}

impl Swipe {
    /// How far the bubble has followed the fingers, either way.
    fn offset(&self) -> f32 {
        if self.sideways == Some(true) {
            self.dx.clamp(-SWIPE_MAX, SWIPE_MAX)
        } else {
            0.
        }
    }
}

/// Where vim mode's message cursor goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Down,
    Up,
    First,
    Last,
    HalfPageDown,
    HalfPageUp,
}

/// Fetch older messages once the top of the list is this many rows away.
const NEAR_TOP: usize = 5;

/// The room's messages, as far as we've got fetching them.
enum Messages {
    /// The latest messages are on their way.
    Loading {
        _task: Task<()>,
        /// Live messages that came meanwhile, applied once loaded.
        early: Vec<Message>,
    },
    Loaded {
        /// Oldest first, so the list can index them top to bottom. Shared
        /// with the list's row renderer, which can't borrow from `RoomView`.
        messages: Rc<Vec<Message>>,
        older: Older,
    },
    Failed(SharedString),
}

/// What's above the oldest message we have.
#[derive(Clone)]
enum Older {
    /// More, not fetched yet; scrolling near the top fetches them.
    More,
    Loading {
        _task: Rc<Task<()>>,
    },
    /// Nothing: this is where the room starts.
    Start,
    Failed(SharedString),
}

/// Whether new messages arrive by themselves.
enum Following {
    /// No realtime connection when the room was opened.
    Off,
    Starting {
        _task: Task<()>,
    },
    On,
    Failed(SharedString),
}

/// Files or an edit being sent from the composer, if any. (Text goes
/// through [`Outgoing`] instead.)
enum Outbox {
    Idle,
    /// One at a time keeps messages in the order they were written.
    Sending {
        _task: Task<()>,
    },
    /// The text went back into the composer; this says why.
    Failed(SharedString),
}

/// A message you wrote that the server doesn't have yet. It's in the list
/// at once, under an ID made here; the server keeps that ID, so its copy
/// (from the reply or realtime) simply replaces this one. Never stored.
struct Outgoing {
    /// As shown until the server's copy comes.
    message: Message,
    /// What goes to the server: the text, after any quote's link.
    text: String,
    /// When it was written, or last retried.
    since: Instant,
    state: Sending,
}

#[derive(Clone, PartialEq)]
enum Sending {
    /// Behind others, sent one at a time to keep them in order.
    Waiting,
    Sent,
    /// The server refused it, or couldn't be reached. Stays until retried
    /// or deleted.
    Failed,
}

/// What a message of yours on its way says beside it, if anything.
#[derive(Clone, Copy, PartialEq)]
enum OutStatus {
    /// Just sent: nothing yet, so a quick server never makes it flash.
    Quiet,
    Sending,
    Failed,
}

/// Telling the server the user has seen everything in the room.
enum Reading {
    Idle,
    Marking {
        _task: Task<()>,
        /// More arrived meanwhile: mark again once this is done.
        again: bool,
    },
}

pub struct RoomView {
    session: Session,
    /// The room's stored messages: shown at once, kept up to date.
    cache: Rc<Cache>,
    /// Everyone's pictures, shared with the rest of the workspace.
    avatars: Entity<Avatars>,
    _avatars_arrive: Subscription,
    /// Pictures and files sent in rooms, shared likewise.
    attachments: Entity<Attachments>,
    _attachments_arrive: Subscription,
    /// The text size changes every row's height.
    _settings_change: Subscription,
    /// Your own names and pictures for people and group chats.
    overrides: Entity<Overrides>,
    _overrides_change: Subscription,
    emoji: Entity<CustomEmojis>,
    _emoji_change: Subscription,
    previews: Entity<Previews>,
    _previews_change: Subscription,
    /// While the room's dialog is open: saving the name as it's typed.
    _name_edit: Option<Subscription>,
    /// Why the last picture chosen in the room's dialog wasn't taken.
    picture_error: Option<String>,
    /// The signed-in user, whose own messages don't need reading.
    my_id: String,
    /// And their username: reactions list who reacted by username.
    my_username: String,
    /// ⌥ Option is held: the message under the mouse shows a reaction bar.
    option_held: bool,
    reading: Reading,
    room: RoomEntry,
    /// For a DM: whether the other person is online, which turns the
    /// header's @ green. Kept up to date by the workspace.
    /// The DM's other person's status, if they're not offline.
    status: Option<UserStatus>,
    /// The connection the room is followed on, if any; see [`Drop`].
    realtime: Option<Realtime>,
    following: Following,
    messages: Messages,
    /// The scrolling list's state: which rows are measured, where it's
    /// scrolled to. Bottom-aligned, so it starts at the newest message.
    /// Row 0 says what's above (`Older`); row `i` is message `i - 1`.
    list: ListState,
    /// Where you write. Grows with the text; Enter sends, Shift+Enter
    /// starts a new line.
    composer: Entity<TextareaState>,
    /// Files to send with the next message, shown above the composer.
    pending: Vec<Pending>,
    /// The emoji picker by the composer, while it's open (made afresh each
    /// time, its search empty).
    composer_emoji: Option<Entity<EmojiPicker>>,
    outbox: Outbox,
    /// Messages you wrote that the server doesn't have yet, oldest first.
    outgoing: Vec<Outgoing>,
    /// Sending the first of `outgoing` that's waiting.
    _sender: Option<Task<()>>,
    _composer_events: Subscription,
    _window_activation: Subscription,
    /// Bringing what's shown up to date (after opening from the cache, or
    /// a reconnect), quietly.
    _catch_up: Option<Task<()>>,
    /// Threads whose replies were fetched (or are being): those the history
    /// left out because they weren't also sent to the room.
    threads_asked: HashSet<String>,
    _threads: Vec<Task<()>>,
    /// A message just jumped to, outlined for a moment.
    flash: Option<String>,
    /// Vim mode's message cursor: the message `r`, `y`, `o` and Enter act
    /// on. Shown only out of the composer.
    cursor: Option<String>,
    /// A public channel the user isn't in, opened to read before joining:
    /// a Join bar instead of the composer, and nothing marked read.
    preview: bool,
    /// Join was clicked; waiting for the server.
    joining: bool,
    /// In vim mode, whether it's normal mode (out of the composer) rather
    /// than insert mode; `None` outside vim mode. Worked out each render.
    vim: Option<bool>,
    _flash: Option<Task<()>>,
    /// The message the next one sent answers: it's sent as a quote of it.
    /// The message the next one sent quotes: a reply, or a forward.
    replying: Option<Quoting>,
    /// One of your messages being edited in the composer, if any.
    editing: Option<Editing>,
    /// A message to scroll to once it's loaded (see `go_to_message`), and
    /// how many older pages were loaded looking for it.
    seeking: Option<String>,
    seek_pages: usize,
    swipe: Option<Swipe>,
    /// Scrolled up more than a screen from the newest message: the
    /// "Jump to present" tab shows on the composer.
    away: bool,
    /// Messages from others that came while `away`, counted on the tab;
    /// kept until it shows again.
    unseen: usize,
    /// Back at the present, the tab sinking into the composer: it's shown
    /// until this ends. (Not with reduce motion: it just goes.)
    tab_leaving: Option<Task<()>>,
    find: Option<Find>,
}

/// The find bar, while it's open: what's typed, and what the server found.
struct Find {
    input: Entity<InputState>,
    /// What's typed is a regular expression, not text.
    regex: bool,
    /// The search for what's typed: its matches are marked in the
    /// messages as soon as it's typed, while the server's asked.
    query: Option<Rc<find::Query>>,
    results: Found,
    /// Waiting out the typing, then asking the server.
    _search: Option<Task<()>>,
    _input_events: Subscription,
}

/// What the find bar found.
enum Found {
    /// Nothing typed.
    Nothing,
    Searching,
    /// The matching messages, newest first, and which one was gone to.
    /// `more`: there may be more than these.
    Messages {
        ids: Vec<String>,
        at: Option<usize>,
        more: bool,
    },
    Failed(SharedString),
    /// What's typed isn't a regular expression.
    NotRegex(SharedString),
}

impl RoomView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: Session,
        realtime: Option<Realtime>,
        cache: Rc<Cache>,
        avatars: Entity<Avatars>,
        attachments: Entity<Attachments>,
        overrides: Entity<Overrides>,
        emoji: Entity<CustomEmojis>,
        previews: Entity<Previews>,
        my_id: String,
        my_username: String,
        room: RoomEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(500.));
        // At the bottom, stay there: as messages come, pictures load, or the
        // composer grows (a reply's quote, files, more lines) and takes room
        // from the list, which pushes the last bubbles up rather than
        // hiding them. Scrolling up stops it; back at the bottom, it resumes.
        list.set_follow_mode(FollowMode::Tail);
        let this = cx.entity().downgrade();
        list.set_scroll_handler(move |event, _, cx| {
            let near_top = event.visible_range.start < NEAR_TOP;
            let this = this.clone();
            // Later, not now: the list is busy scrolling and can't be
            // changed from inside its own handler.
            cx.defer(move |cx| {
                _ = this.update(cx, |this, cx| {
                    if near_top {
                        this.load_older(cx);
                    }
                    this.check_away(cx);
                });
            });
        });

        // Stored: show them now, bring them up to date below. Else fetch.
        let stored = cache.latest(room.id(), PAGE);
        let from_cache = !stored.is_empty();
        match stored.len() {
            0 => log::debug!("room {}: nothing stored, fetching", room.name()),
            n => log::debug!("room {}: showing {n} messages from the cache", room.name()),
        }
        let messages = if from_cache {
            list.reset(stored.len() + 1);
            Messages::Loaded {
                messages: Rc::new(stored),
                older: Older::More,
            }
        } else {
            Messages::Loading {
                _task: Self::fetch_latest(session.clone(), &room, cx),
                early: Vec::new(),
            }
        };
        let following = match &realtime {
            Some(realtime) => Following::Starting {
                _task: Self::follow(realtime.clone(), room.id().to_owned(), cx),
            },
            None => Following::Off,
        };
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(format!("Message {}", room.name()))
        });
        let _composer_events = cx.subscribe_in(&composer, window, |this, _, event, window, cx| {
            // Shift+Enter is a new line; the textarea inserts it itself.
            if let InputEvent::PressEnter { shift: false, .. } = event {
                this.send(window, cx);
            }
        });
        // Ready to type as soon as the room opens.
        composer.update(cx, |composer, cx| composer.focus(window, cx));

        // Back to the window: whatever came meanwhile is now seen.
        let _window_activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.mark_read(cx);
            } else if this.option_held {
                // Let go elsewhere, maybe: we'd not hear of it.
                this.option_held = false;
                cx.notify();
            }
        });

        // A picture came in: redraw, it may be on screen.
        let _avatars_arrive = cx.observe(&avatars, |_, _, cx| cx.notify());
        // Likewise for attachments' pictures. One without a size from the
        // server changes its row's height when it comes.
        let _attachments_arrive = cx.observe(&attachments, |this, attachments, cx| {
            if let Messages::Loaded { messages, .. } = &this.messages
                && attachments.read(cx).sized_any(messages)
            {
                this.list.remeasure();
            }
            cx.notify();
        });

        let _settings_change = cx.observe_global::<Settings>(|this, cx| {
            this.list.remeasure();
            cx.notify();
        });
        // Your names are on the messages: a longer one can wrap.
        let _overrides_change = cx.observe(&overrides, |this, _, cx| {
            this.list.remeasure();
            cx.notify();
        });
        // An emoji's picture arrived: it takes the place `:name:` did.
        let _emoji_change = cx.observe(&emoji, |this, _, cx| {
            this.list.remeasure();
            cx.notify();
        });
        let _previews_change = cx.observe(&previews, |this, _, cx| {
            this.list.remeasure();
            cx.notify();
        });

        let mut this = Self {
            _settings_change,
            overrides,
            _overrides_change,
            emoji,
            _emoji_change,
            previews,
            _previews_change,
            _name_edit: None,
            picture_error: None,
            session,
            cache,
            avatars,
            _avatars_arrive,
            attachments,
            _attachments_arrive,
            my_id,
            my_username,
            option_held: false,
            reading: Reading::Idle,
            room,
            status: None,
            realtime,
            following,
            messages,
            list,
            composer,
            pending: Vec::new(),
            composer_emoji: None,
            outbox: Outbox::Idle,
            outgoing: Vec::new(),
            _sender: None,
            _composer_events,
            _window_activation,
            _catch_up: None,
            threads_asked: HashSet::new(),
            _threads: Vec::new(),
            flash: None,
            cursor: None,
            vim: None,
            preview: false,
            joining: false,
            _flash: None,
            replying: None,
            editing: None,
            seeking: None,
            seek_pages: 0,
            swipe: None,
            away: false,
            unseen: 0,
            tab_leaving: None,
            find: None,
        };
        if from_cache {
            this.want_avatars(cx);
            this._catch_up = Some(this.sync(cx));
        }
        // Opening a room is reading it.
        if this.room.has_news() {
            this.mark_read(cx);
        }
        this
    }

    /// Tells the server the user has read the room, which then announces
    /// it (realtime), clearing the room's marker in the list.
    fn mark_read(&mut self, cx: &mut Context<Self>) {
        // Not in the room: nothing of ours to mark.
        if self.preview {
            return;
        }
        // Read here: its notification has done its job.
        crate::notifications::dismiss(self.room.id(), cx);
        match &mut self.reading {
            // One request at a time, and one more after it at most.
            Reading::Marking { again, .. } => *again = true,
            Reading::Idle => {
                let session = self.session.clone();
                let room_id = self.room.id().to_owned();
                let task = cx.spawn(async move |this, cx| {
                    let result =
                        tokio_bridge::run(async move { session.mark_read(&room_id).await }).await;
                    _ = this.update(cx, |this, cx| {
                        let again = matches!(this.reading, Reading::Marking { again: true, .. });
                        this.reading = Reading::Idle;
                        match result {
                            // Not worth interrupting anyone for: the room
                            // just keeps its marker until next time.
                            Err(error) => log::warn!("couldn't mark the room read: {error}"),
                            Ok(()) if again => this.mark_read(cx),
                            Ok(()) => {}
                        }
                    });
                });
                self.reading = Reading::Marking {
                    _task: task,
                    again: false,
                };
            }
        }
    }

    /// Sends what's in the composer, and empties it. Text shows in the room
    /// at once and goes in turn (see [`Outgoing`]); files go as before: if
    /// they fail, they and the text go back above the composer.
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Outbox::Sending { .. } = self.outbox {
            return;
        }
        if self.editing.is_some() {
            return self.save_edit(window, cx);
        }
        let text = self.composer.read(cx).value().trim().to_owned();
        // A forward goes as it is, words or not; anything else needs some.
        let forwarding = self
            .replying
            .as_ref()
            .is_some_and(|quoting| quoting.forwarded);
        if text.is_empty() && self.pending.is_empty() && !forwarding {
            return;
        }
        self.composer
            .update(cx, |composer, cx| composer.set_value("", window, cx));
        let reply = self.replying.take();
        let quote = reply.as_ref().map(|quoting| quoting.link.clone());
        if !self.pending.is_empty() {
            let files = std::mem::take(&mut self.pending);
            return self.send_files(text, quote, reply, files, window, cx);
        }

        // Shown now, sent in turn.
        let text = format!("{}{text}", quote.unwrap_or_default());
        let message = draft_message(
            message::new_id(),
            self.room.id(),
            &self.my_id,
            &self.my_username,
            &text,
            reply.as_ref(),
        );
        log::debug!(
            "room {}: message {} written, queued ({} before it)",
            self.room.name(),
            message.id,
            self.outgoing.len()
        );
        self.remind(message.id.clone(), cx);
        self.apply(message.clone());
        self.outgoing.push(Outgoing {
            message,
            text,
            since: Instant::now(),
            state: Sending::Waiting,
        });
        self.outbox = Outbox::Idle;
        self.send_next(cx);
        cx.notify();
    }

    /// Sends the first message that's waiting, unless one is on its way.
    /// One at a time: they arrive in the order they were written.
    fn send_next(&mut self, cx: &mut Context<Self>) {
        if self._sender.is_some() {
            return;
        }
        let Some(next) = self
            .outgoing
            .iter_mut()
            .find(|outgoing| outgoing.state == Sending::Waiting)
        else {
            return;
        };
        next.state = Sending::Sent;
        let id = next.message.id.clone();
        let text = next.text.clone();
        log::debug!("room {}: sending message {id}", self.room.name());
        let session = self.session.clone();
        let room_id = self.room.id().to_owned();
        self._sender = Some(cx.spawn(async move |this, cx| {
            let sending = id.clone();
            let result =
                tokio_bridge::run(
                    async move { session.send_with_id(&room_id, &sending, &text).await },
                )
                .await;
            _ = this.update(cx, |this, cx| {
                this._sender = None;
                match result {
                    Ok(message) => {
                        log::debug!("room {}: message {id} sent", this.room.name());
                        // Realtime brings it too; whichever is second replaces the first.
                        this.take_in(vec![message]);
                        this.want_avatars(cx);
                    }
                    Err(error) => {
                        log::warn!("room {}: message {id} not sent: {error}", this.room.name());
                        if let Some(outgoing) =
                            this.outgoing.iter_mut().find(|o| o.message.id == id)
                        {
                            outgoing.state = Sending::Failed;
                        }
                        this.remeasure_message(&id);
                    }
                }
                this.send_next(cx);
                cx.notify();
            });
        }));
    }

    /// Redraws a message of yours once it's waited long enough to say
    /// "Sending…", if it's still on its way.
    fn remind(&self, id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SENDING_AFTER).await;
            _ = this.update(cx, |this, cx| {
                if this.outgoing.iter().any(|o| o.message.id == id) {
                    log::debug!("room {}: message {id} still sending", this.room.name());
                    this.remeasure_message(&id);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// "Retry" on a message that wasn't sent: it goes again, at the end.
    fn retry_outgoing(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self
            .outgoing
            .iter()
            .position(|o| o.message.id == id && o.state == Sending::Failed)
        else {
            return;
        };
        log::debug!("room {}: retrying message {id}", self.room.name());
        let mut outgoing = self.outgoing.remove(index);
        self.remove_shown(id);
        outgoing.message.sent_at = Timestamp::now();
        outgoing.since = Instant::now();
        outgoing.state = Sending::Waiting;
        self.apply(outgoing.message.clone());
        self.outgoing.push(outgoing);
        self.remind(id.to_owned(), cx);
        self.send_next(cx);
        cx.notify();
    }

    /// "Delete" on a message that wasn't sent: it's dropped.
    fn discard_outgoing(&mut self, id: &str, cx: &mut Context<Self>) {
        let before = self.outgoing.len();
        self.outgoing
            .retain(|o| !(o.message.id == id && o.state == Sending::Failed));
        if self.outgoing.len() < before {
            log::debug!("room {}: unsent message {id} deleted", self.room.name());
            self.remove_shown(id);
            cx.notify();
        }
    }

    /// Whether this is a message of yours the server doesn't have yet.
    fn is_outgoing(&self, id: &str) -> bool {
        self.outgoing.iter().any(|o| o.message.id == id)
    }

    /// What each message on its way says beside it, by ID.
    fn out_statuses(&self) -> HashMap<String, OutStatus> {
        self.outgoing
            .iter()
            .map(|o| {
                let status = match o.state {
                    Sending::Failed => OutStatus::Failed,
                    _ if o.since.elapsed() >= SENDING_AFTER => OutStatus::Sending,
                    _ => OutStatus::Quiet,
                };
                (o.message.id.clone(), status)
            })
            .collect()
    }

    /// Puts messages on their way into the list, if it lost them (a fresh
    /// load replaces everything).
    fn show_outgoing(&mut self) {
        let missing: Vec<Message> = self
            .outgoing
            .iter()
            .filter(|o| !self.has_message(&o.message.id))
            .map(|o| o.message.clone())
            .collect();
        for message in missing {
            self.apply(message);
        }
    }

    /// Takes a message out of the list, not the cache.
    fn remove_shown(&mut self, id: &str) {
        let Messages::Loaded { messages, .. } = &mut self.messages else {
            return;
        };
        if let Some(index) = messages.iter().rposition(|m| m.id == id) {
            Rc::make_mut(messages).remove(index);
            self.list.splice(index + 1..index + 2, 0);
            self.list.remeasure_items(index + 1..index + 2);
        }
    }

    /// A message's row changed size, maybe.
    fn remeasure_message(&mut self, id: &str) {
        if let Some(index) = self
            .loaded()
            .and_then(|messages| messages.iter().rposition(|m| m.id == id))
        {
            self.list.remeasure_items(index + 1..index + 2);
        }
    }

    /// The box at the bottom: floats on the room, a step lighter, like Cinny's.
    /// Sends each file as its own message, in order, what was typed going
    /// with the first. On a failure, that file and the rest go back above
    /// the composer (and the text, if it hadn't gone), to try again.
    fn send_files(
        &mut self,
        text: String,
        quote: Option<String>,
        mut reply: Option<Quoting>,
        files: Vec<Pending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session.clone();
        let room_id = self.room.id().to_owned();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut text = Some(text).filter(|text| !text.is_empty());
            // A reply goes with the first file, as its text does.
            let mut quote = quote;
            for (index, file) in files.iter().enumerate() {
                let reading = file.clone();
                let read = cx.background_spawn(async move { reading.read() }).await;
                let result = match read {
                    Ok(bytes) => {
                        let session = session.clone();
                        let room_id = room_id.clone();
                        let (name, content_type) = (file.name.clone(), file.content_type.clone());
                        let msg = match (&quote, &text) {
                            (None, None) => None,
                            (quote, text) => Some(format!(
                                "{}{}",
                                quote.as_deref().unwrap_or_default(),
                                text.as_deref().unwrap_or_default()
                            )),
                        };
                        let with = FileMessage {
                            msg,
                            ..FileMessage::default()
                        };
                        tokio_bridge::run(async move {
                            session
                                .send_file(&room_id, &name, &content_type, bytes, &with)
                                .await
                        })
                        .await
                        .map_err(|error| error.to_string())
                    }
                    Err(error) => Err(format!("couldn't read it: {error}")),
                };
                match result {
                    Ok(message) => {
                        text = None;
                        quote = None;
                        reply = None;
                        log::debug!("sent {} ({} bytes)", file.name, file.size);
                        _ = this
                            .update_in(cx, |this, window, cx| this.on_message(message, window, cx));
                    }
                    Err(error) => {
                        let unsent = files[index..].to_vec();
                        _ = this.update_in(cx, |this, window, cx| {
                            this.outbox = Outbox::Failed(
                                format!("Couldn't send {}: {error}", file.name).into(),
                            );
                            // Before any added meanwhile.
                            this.pending.splice(0..0, unsent);
                            if this.replying.is_none() {
                                this.replying = reply;
                            }
                            if let Some(text) = text
                                && this.composer.read(cx).value().is_empty()
                            {
                                this.composer.update(cx, |composer, cx| {
                                    composer.set_value(text, window, cx)
                                });
                            }
                            cx.notify();
                        });
                        return;
                    }
                }
            }
            _ = this.update(cx, |this, cx| {
                this.outbox = Outbox::Idle;
                cx.notify();
            });
        });
        self.outbox = Outbox::Sending { _task: task };
        cx.notify();
    }

    /// Adds files to send with the next message.
    fn attach(&mut self, files: impl IntoIterator<Item = Pending>, cx: &mut Context<Self>) {
        let files: Vec<Pending> = files.into_iter().collect();
        // Pictures get thumbnails, made off the main thread: a big photo
        // takes a moment to decode.
        for file in files.iter().filter(|file| file.is_picture()) {
            let id = file.id;
            let file = file.clone();
            let making = cx.background_spawn(async move { file.thumbnail() });
            cx.spawn(async move |this, cx| {
                let thumb = making.await;
                log::debug!(
                    "a waiting picture's thumbnail: {}",
                    thumb
                        .as_ref()
                        .map_or("couldn't read it".to_owned(), |png| format!(
                            "{} bytes",
                            png.len()
                        ))
                );
                let Some(png) = thumb else { return };
                _ = this.update(cx, |this, cx| {
                    // Unless it was taken out (or sent) meanwhile.
                    if let Some(file) = this.pending.iter_mut().find(|file| file.id == id) {
                        file.thumb = Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)));
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.pending.extend(files);
        cx.notify();
    }

    /// The paperclip: the system's file picker, several files at once.
    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                _ = this.update_in(cx, |this, window, cx| {
                    this.attach(paths.iter().filter_map(|path| Pending::from_path(path)), cx);
                    this.focus_composer(window, cx);
                });
            }
        })
        .detach();
    }

    /// The smiley by the composer was clicked (open) or the picker was left
    /// (closed): a fresh picker, its search focused, or none.
    fn composer_emoji_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !open {
            log::debug!("room {}: composer emoji picker closed", self.room.name());
            self.composer_emoji = None;
            cx.notify();
            return;
        }
        log::debug!("room {}: composer emoji picker opened", self.room.name());
        let view = cx.entity().downgrade();
        let picker = cx.new(|cx| {
            EmojiPicker::new(
                self.emoji.clone(),
                move |name, text, window, cx| {
                    _ = view.update(cx, |view, cx| view.insert_emoji(&name, text, window, cx));
                },
                window,
                cx,
            )
        });
        // After the popover has taken the focus for itself.
        let search = picker.read(cx).search_focus(cx);
        cx.defer_in(window, move |_, window, cx| search.focus(window, cx));
        self.composer_emoji = Some(picker);
        cx.notify();
    }

    /// An emoji picked by the composer: a standard one's character, or the
    /// server's own as `:name:`, in place of what's selected there. The
    /// picker closes, and the focus goes back to the text.
    fn insert_emoji(
        &mut self,
        name: &str,
        text: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inserted = match text {
            Some(text) => text.to_owned(),
            None => format!(":{name}:"),
        };
        log::debug!("room {}: inserting emoji {name}", self.room.name());
        self.composer_emoji = None;
        self.composer.update(cx, |composer, cx| {
            composer.replace(inserted, window, cx);
            composer.focus(window, cx);
        });
        cx.notify();
    }

    /// Cmd+V: a copied picture (a screenshot, say) or files copied in the
    /// Finder are attached; anything else is left to the composer's own
    /// paste, by passing the key on.
    fn paste_files(&mut self, _: &PasteFiles, _: &mut Window, cx: &mut Context<Self>) {
        let files: Vec<Pending> = cx
            .read_from_clipboard()
            .map(|clipboard| {
                clipboard
                    .entries()
                    .iter()
                    .flat_map(|entry| match entry {
                        ClipboardEntry::Image(image) => vec![Pending::from_image(image)],
                        ClipboardEntry::ExternalPaths(paths) => paths
                            .paths()
                            .iter()
                            .filter_map(|path| Pending::from_path(path))
                            .collect(),
                        _ => Vec::new(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if files.is_empty() {
            return cx.propagate();
        }
        self.attach(files, cx);
    }

    /// Opens the room as a preview: see [`Self::preview`].
    pub fn previewing(mut self) -> Self {
        self.preview = true;
        self
    }

    /// Instead of the composer while previewing: what this is, and Join.
    fn join_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let room_id = self.room.id().to_owned();
        div()
            .flex_none()
            .pt(px(14.))
            .px_4()
            .pb_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .h(COMPOSER_HEIGHT)
                    .px_4()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.input)
                    .rounded(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "You're not in #{} yet.",
                                self.room.subscription.name
                            )),
                    )
                    .child(
                        Button::new("join")
                            .primary()
                            .small()
                            .label("Join")
                            .loading(self.joining)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.joining = true;
                                cx.notify();
                                crate::workspace::join_channel(room_id.clone(), window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Join didn't work out: the button can be clicked again.
    pub fn join_failed(&mut self, cx: &mut Context<Self>) {
        self.joining = false;
        cx.notify();
    }

    fn composer(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.preview {
            return self.join_bar(cx);
        }
        let reply_bar = self.reply_bar(cx);
        let theme = cx.theme();
        // Padding that makes one line a box of `COMPOSER_HEIGHT`, whatever
        // the font size, with the text 13 px from the sides as in Cinny.
        let line = theme.font_size * TEXTAREA_LINE_HEIGHT;
        let pad_y = ((COMPOSER_HEIGHT - line) / 2. - TEXTAREA_PADDING_Y).max(px(0.));
        let pad_x = px(13.) - TEXTAREA_PADDING_X;
        // The button sits at the bottom, centred on the last line.
        let button_pad = (COMPOSER_HEIGHT - BUTTON_HEIGHT) / 2.;
        let problem = match &self.outbox {
            Outbox::Failed(error) => Some(error.clone()),
            Outbox::Idle | Outbox::Sending { .. } => None,
        };
        // The tab sits on the box, merged with its top edge, unless
        // something's above the box; then it sits on that, a tab of its own.
        let on_box = problem.is_none() && self.pending.is_empty() && reply_bar.is_none();
        let jump_tab =
            (self.away || self.tab_leaving.is_some()).then(|| self.jump_tab(on_box, self.away, cx));
        let theme = cx.theme();
        let this = cx.entity().downgrade();
        let remove = move |index: usize, _: &mut Window, cx: &mut App| {
            _ = this.update(cx, |this, cx| {
                if index < this.pending.len() {
                    this.pending.remove(index);
                    cx.notify();
                }
            });
        };
        div()
            // Where Escape means "leave the composer" (see `workspace::bind_keys`).
            .key_context("Composer")
            .on_action(cx.listener(Self::paste_files))
            .on_action(cx.listener(|this, _: &EditLastMessage, window, cx| {
                if !this.edit_last(window, cx) {
                    cx.propagate();
                }
            }))
            .flex_none()
            // Clear of the last message above, and of the window's edges.
            .pt(px(14.))
            .px_4()
            .pb_4()
            .child(
                // Everything in the composer, so the tab sits on its top.
                div()
                    .relative()
                    .children(
                        problem.map(|error| {
                            div().pb_1().text_sm().text_color(theme.danger).child(error)
                        }),
                    )
                    .when(!self.pending.is_empty(), |composer| {
                        composer.child(uploads::chips(&self.pending, remove, cx))
                    })
                    .children(reply_bar)
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.input)
                            .rounded(px(8.))
                            .child(div().flex_none().py(button_pad).pl(button_pad).child(
                                composer_button("attach", IconName::Paperclip, cx).on_click(
                                    cx.listener(|this, _, window, cx| this.pick_files(window, cx)),
                                ),
                            ))
                            .child(self.emoji_button(button_pad, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px(pad_x)
                                    .py(pad_y)
                                    .child(Textarea::new(&self.composer).appearance(false)),
                            )
                            // Vim mode's mode, as Zed shows it.
                            .children(self.vim.map(|normal| {
                                div()
                                    .flex_none()
                                    .pb(button_pad + px(6.))
                                    .pl_2()
                                    .text_xs()
                                    .font_family("monospace")
                                    .text_color(if normal {
                                        theme.muted_foreground
                                    } else {
                                        theme.primary
                                    })
                                    .child(if normal { "NORMAL" } else { "INSERT" })
                            }))
                            .child(
                                div().flex_none().p(button_pad).child(
                                    composer_button("send", IconName::SendHorizontal, cx)
                                        .loading(matches!(self.outbox, Outbox::Sending { .. }))
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.send(window, cx)
                                            }),
                                        ),
                                ),
                            ),
                    )
                    // After the box, so it's drawn over the box's border.
                    .children(jump_tab),
            )
            .into_any_element()
    }

    /// "Jump to present", while scrolled up: a tab rising out of the top of
    /// the composer, in its colours, with how many messages came since.
    /// On the box (`on_box`), it has no bottom edge and covers the box's
    /// top border where they meet, so the two read as one.
    ///
    /// It rises out of the composer as it shows (`showing`) and sinks back
    /// as it goes, from behind the composer's top edge; with reduce motion
    /// GPUI skips to the end of each, so it's just there, or gone.
    fn jump_tab(&self, on_box: bool, showing: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let tab = div()
            .id("jump-to-present")
            .relative()
            .flex()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_0p5()
            .text_xs()
            .text_color(theme.muted_foreground)
            .bg(theme.secondary)
            .border_color(theme.input)
            .cursor_pointer()
            .hover(|tab| tab.bg(theme.secondary_hover).text_color(theme.foreground))
            .map(|tab| {
                if on_box {
                    tab.border_t_1().border_l_1().border_r_1().rounded_t(px(8.))
                } else {
                    tab.border_1().rounded(px(8.)).mb_1()
                }
            })
            .child(Icon::new(IconName::ArrowDown).size_3())
            .child("Jump to present")
            .when(self.unseen > 0, |tab| {
                tab.child(
                    div()
                        .px_1p5()
                        .rounded_full()
                        .bg(theme.primary)
                        .text_color(theme.primary_foreground)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{} new", self.unseen)),
                )
            })
            .when(showing, |tab| {
                tab.on_click(cx.listener(|this, _, _, cx| this.jump_to_present(cx)))
            });
        // Moved down by `hidden` times `depth` (0: all shown, 1: all behind
        // the composer). `depth` is a bit more than the tab's height (its
        // small text's line, padding and border) at any text size. A new id
        // each way, so each plays from its start.
        let depth = theme.font_size * 1.5 + px(6.);
        let (id, from, to) = if showing {
            ("jump-tab-rise", 1., 0.)
        } else {
            ("jump-tab-sink", 0., 1.)
        };
        let tab = tab.with_animation(
            id,
            Animation::new(TAB_SLIDE).with_easing(ease_out_quint()),
            move |tab, delta| {
                let hidden = from + (to - from) * delta;
                tab.top(depth * hidden)
            },
        );
        // Centred above the composer, its bottom on the composer's top, and
        // clipped there, so the tab slides out from behind it. On the box,
        // 1 px lower, over its border, hiding it where they meet.
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_full()
            .when(on_box, |clip| clip.mb(px(-1.)))
            .overflow_hidden()
            .flex()
            .justify_center()
            .child(tab)
            .into_any_element()
    }

    /// The smiley next to the paperclip: the emoji picker, opening upwards
    /// from it.
    fn emoji_button(&self, button_pad: Pixels, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let picker = self.composer_emoji.clone();
        div().flex_none().py(button_pad).child(
            Popover::new("composer-emoji")
                // The popover's own corner at the button: it sits above,
                // its left edge in line with the button's.
                .anchor(Anchor::BottomLeft)
                .open(picker.is_some())
                .on_open_change(move |open, window, cx| {
                    _ = view.update(cx, |view, cx| view.composer_emoji_open(*open, window, cx));
                })
                .trigger(composer_button("emoji", IconName::FaceSlightlySmiling, cx))
                .w(px(356.))
                .children(picker),
        )
    }

    /// Asks the server for this room's messages as they happen; they come
    /// in through the workspace, to [`Self::on_message`].
    fn follow(realtime: Realtime, room_id: String, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let result =
                tokio_bridge::run(async move { realtime.subscribe_room(&room_id).await }).await;
            _ = this.update(cx, |this, cx| {
                this.following = match result {
                    Ok(()) => Following::On,
                    Err(error) => Following::Failed(format!("Not live: {error}").into()),
                };
                cx.notify();
            });
        })
    }

    /// The realtime connection is up (again, or at last): follow the room
    /// if it wasn't followed yet. (Once followed, the library itself
    /// restores the subscription after a reconnect.)
    pub fn connected(&mut self, realtime: &Realtime, cx: &mut Context<Self>) {
        if let Following::Off = self.following {
            self.realtime = Some(realtime.clone());
            self.following = Following::Starting {
                _task: Self::follow(realtime.clone(), self.room.id().to_owned(), cx),
            };
        }
    }

    /// Puts the focus in the composer, ready to type.
    pub fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// After a reconnect: fills in what came while the connection was down.
    pub fn catch_up(&mut self, cx: &mut Context<Self>) {
        match &self.messages {
            Messages::Loaded { .. } => {}
            // Still fetching: that brings the latest anyway.
            Messages::Loading { .. } => return,
            // A good moment to try again.
            Messages::Failed(_) => return self.load(cx),
        }
        self._catch_up = Some(self.sync(cx));
    }

    /// Brings what's shown (and stored) up to date: asks the server what
    /// changed since the stored room's last sync. Nothing visible changes
    /// but what's new. With nothing stored to sync from, merges in the
    /// latest page instead (should more than a page have come, the older
    /// ones stay missing until the room is reopened).
    fn sync(&self, cx: &mut Context<Self>) -> Task<()> {
        let session = self.session.clone();
        let room_id = self.room.id().to_owned();
        let kind = self.room.subscription.kind;
        let name = self.room.name().to_owned();
        let Some(since) = self.cache.stored_room(&room_id).synced_at else {
            log::debug!("room {name}: nothing to sync from, merging the latest page");
            return cx.spawn(async move |this, cx| {
                let result =
                    tokio_bridge::run(
                        async move { session.history(&room_id, kind, PAGE, None).await },
                    )
                    .await;
                _ = this.update(cx, |this, cx| match result {
                    Ok(page) => {
                        this.take_in(page);
                        this.want_avatars(cx);
                        cx.notify();
                    }
                    // What's shown stays; the next reconnect tries again.
                    Err(error) => log::warn!("couldn't catch up on the room: {error}"),
                });
            });
        };
        log::debug!("room {name}: asking the server what changed since {since}");
        cx.spawn(async move |this, cx| {
            let id = room_id.clone();
            let result =
                tokio_bridge::run(async move { session.sync_messages(&id, since).await }).await;
            _ = this.update(cx, |this, cx| match result {
                // Never seen on a real server; if it happens, start afresh
                // rather than leave a gap.
                Ok(changes) if changes.more => {
                    log::warn!("room {name}: the server held changes back; starting afresh");
                    this.cache.forget_room(&room_id);
                    this.load(cx);
                }
                Ok(changes) => {
                    log::debug!(
                        "room {name}: {} updated, {} deleted since then",
                        changes.updated.len(),
                        changes.deleted.len()
                    );
                    let newest = changes
                        .updated
                        .iter()
                        .filter_map(|m| m.updated_at)
                        .chain(changes.deleted.iter().map(|d| d.deleted_at))
                        .max();
                    for deleted in &changes.deleted {
                        this.on_message_deleted(&deleted.id, cx);
                    }
                    this.take_in(changes.updated);
                    if let Some(newest) = newest {
                        this.cache.synced(&room_id, newest);
                    }
                    this.want_avatars(cx);
                    cx.notify();
                }
                Err(error) => log::warn!("couldn't bring the room up to date: {error}"),
            });
        })
    }

    /// Messages that arrived or changed: stored, and shown if they belong in
    /// what's loaded. Older than the oldest loaded: that's not on screen,
    /// and the cache decides whether it keeps them.
    fn take_in(&mut self, mut messages: Vec<Message>) {
        self.cache.merge(self.room.id(), &messages);
        // Ours, arrived: no longer on its way (even one that seemed to fail).
        if !self.outgoing.is_empty() {
            let arrived: HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
            self.outgoing
                .retain(|o| !arrived.contains(o.message.id.as_str()));
        }
        let Messages::Loaded {
            messages: loaded, ..
        } = &self.messages
        else {
            return;
        };
        let oldest = loaded.first().map(|m| m.sent_at);
        messages.retain(|m| oldest.is_none_or(|oldest| m.sent_at >= oldest));
        // Oldest first, so each lands after the one before.
        messages.sort_by_key(|m| m.sent_at);
        for message in messages {
            self.apply(message);
        }
    }

    /// Asks for the pictures of everyone who wrote in what's loaded, and of
    /// the pictures sent in it. Those already fetched (or tried) aren't
    /// asked for again.
    fn want_avatars(&mut self, cx: &mut Context<Self>) {
        self.want_threads(cx);
        let Messages::Loaded { messages, .. } = &self.messages else {
            return;
        };
        let messages = messages.clone();
        want_pictures(&messages, &self.avatars, &self.attachments, &self.emoji, cx);
        let pictures: Vec<String> = messages
            .iter()
            .flat_map(Message::link_previews)
            .filter_map(|preview| preview.image)
            .collect();
        self.previews
            .update(cx, |previews, cx| previews.want(pictures, cx));
    }

    /// Fetches the replies of threads that say they have more than are
    /// loaded: replies not also sent to the room aren't in its history.
    /// They're stored and shown like any message, in time order, each
    /// showing what it answers. Each thread is asked about once.
    fn want_threads(&mut self, cx: &mut Context<Self>) {
        let Messages::Loaded { messages, .. } = &self.messages else {
            return;
        };
        let missing: Vec<String> = messages
            .iter()
            .filter(|parent| {
                let said = parent.reply_count.unwrap_or(0) as usize;
                said > 0
                    && !self.threads_asked.contains(&parent.id)
                    && messages
                        .iter()
                        .filter(|m| m.thread_id.as_deref() == Some(parent.id.as_str()))
                        .count()
                        < said
            })
            .map(|parent| parent.id.clone())
            .collect();
        for thread_id in missing {
            log::debug!(
                "room {}: thread {thread_id} has replies not loaded, fetching them",
                self.room.name()
            );
            self.threads_asked.insert(thread_id.clone());
            let session = self.session.clone();
            self._threads.push(cx.spawn(async move |this, cx| {
                let result = tokio_bridge::run(async move {
                    session.thread_replies(&thread_id, THREAD_PAGE, 0).await
                })
                .await;
                _ = this.update(cx, |this, cx| match result {
                    Ok(page) => {
                        log::debug!(
                            "room {}: {} of a thread's {} replies fetched",
                            this.room.name(),
                            page.replies.len(),
                            page.total
                        );
                        this.take_in(page.replies);
                        this.want_avatars(cx);
                        cx.notify();
                    }
                    Err(error) => log::warn!("couldn't fetch a thread's replies: {error}"),
                });
            }));
        }
    }

    /// Starts a reply to `message`: the composer says so, and what's sent
    /// next quotes it. Replying to another message instead replaces it.
    pub fn reply_to(&mut self, message: Message, window: &mut Window, cx: &mut Context<Self>) {
        // The server doesn't have it yet: nothing to link to.
        if self.is_outgoing(&message.id) {
            return;
        }
        log::debug!("room {}: replying to a message", self.room.name());
        self.cancel_edit(window, cx);
        self.replying = Some(Quoting {
            link: self.quote_link(&message),
            message,
            forwarded: false,
        });
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Starts forwarding `message` (from any room) here: the composer shows
    /// it, and what's sent next, with or without words, quotes it.
    pub fn forward_here(&mut self, forward: Forward, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("room {}: forwarding a message here", self.room.name());
        self.replying = Some(Quoting {
            message: forward.message,
            link: forward.link,
            forwarded: true,
        });
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// `message`, ready to forward: with the link that quotes it from here.
    fn forward_of(&self, message: Message) -> Forward {
        log::debug!(
            "room {}: forwarding a message, choosing where",
            self.room.name()
        );
        Forward {
            link: self.quote_link(&message),
            message,
        }
    }

    /// Drops the reply being written, if any; says whether there was one
    /// (Escape drops it before leaving the composer).
    pub fn cancel_reply(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.replying.take().is_some();
        if had {
            log::debug!("room {}: reply or forward cancelled", self.room.name());
            cx.notify();
        }
        had
    }

    /// Starts editing one of your messages: its text in the composer (what
    /// was being written there comes back after), the message above it.
    pub fn edit(&mut self, message: Message, window: &mut Window, cx: &mut Context<Self>) {
        if message.author.id != self.my_id
            || message.system.is_some()
            || self.is_outgoing(&message.id)
        {
            return;
        }
        log::debug!("room {}: editing a message", self.room.name());
        self.replying = None;
        let shown = message.shown_text().to_owned();
        // A quote link before the words stays, hidden as it is in the bubble.
        let prefix = message
            .text
            .strip_suffix(shown.as_str())
            .unwrap_or_default()
            .to_owned();
        let draft = match self.editing.take() {
            Some(editing) => editing.draft,
            None => self.composer.read(cx).value().to_string(),
        };
        self.composer
            .update(cx, |composer, cx| composer.set_value(shown, window, cx));
        self.editing = Some(Editing {
            message,
            prefix,
            draft,
        });
        self.focus_composer(window, cx);
        // At the end of the text, to carry on from there.
        window.dispatch_action(Box::new(MoveToEnd), cx);
        cx.notify();
    }

    /// Stops editing, putting back what was being written before; says
    /// whether there was an edit (Escape drops it before leaving the composer).
    pub fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(editing) = self.editing.take() else {
            return false;
        };
        log::debug!("room {}: edit cancelled", self.room.name());
        self.composer.update(cx, |composer, cx| {
            composer.set_value(editing.draft, window, cx)
        });
        cx.notify();
        true
    }

    /// Up in an empty composer: edits your newest message. Says whether it did.
    pub fn edit_last(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.editing.is_some() || !self.composer.read(cx).value().is_empty() {
            return false;
        }
        let Some(message) = self.loaded().and_then(|messages| {
            messages
                .iter()
                .rev()
                .find(|message| message.author.id == self.my_id && message.system.is_none())
                .cloned()
        }) else {
            return false;
        };
        if self.is_outgoing(&message.id) {
            return false;
        }
        self.edit(message, window, cx);
        true
    }

    /// Enter while editing: saves the new text; with none left, asks to
    /// delete the message instead.
    fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let text = self.composer.read(cx).value().trim().to_owned();
        if text.is_empty() {
            self.editing = Some(editing.clone());
            return self.confirm_delete(editing.message, window, cx);
        }
        self.composer.update(cx, |composer, cx| {
            composer.set_value(editing.draft.clone(), window, cx)
        });
        cx.notify();
        if text == editing.message.shown_text().trim() {
            log::debug!("room {}: edit unchanged", self.room.name());
            return;
        }
        log::debug!("room {}: saving an edit", self.room.name());
        let session = self.session.clone();
        let room_id = self.room.id().to_owned();
        let message_id = editing.message.id.clone();
        let new_text = format!("{}{text}", editing.prefix);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result =
                tokio_bridge::run(
                    async move { session.edit(&room_id, &message_id, &new_text).await },
                )
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.outbox = Outbox::Idle;
                match result {
                    // Realtime brings it too; whichever is second replaces the first.
                    Ok(message) => this.on_message(message, window, cx),
                    Err(error) => {
                        log::warn!("couldn't save an edit: {error}");
                        this.outbox =
                            Outbox::Failed(format!("Couldn't save the edit: {error}").into());
                        // Back to editing, with what was typed.
                        this.edit(editing.message, window, cx);
                        this.composer
                            .update(cx, |composer, cx| composer.set_value(text, window, cx));
                    }
                }
                cx.notify();
            });
        });
        self.outbox = Outbox::Sending { _task: task };
    }

    /// Asks before deleting one of your messages, then deletes it.
    pub fn confirm_delete(
        &mut self,
        message: Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if message.author.id != self.my_id
            || message.system.is_some()
            || self.is_outgoing(&message.id)
        {
            return;
        }
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let message = message.clone();
            alert
                .title("Delete this message?")
                .description("It's deleted for everyone in the room.")
                .show_cancel(true)
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let message = message.clone();
                    _ = this.update(cx, |view, cx| view.delete(message, window, cx));
                    // Closes the dialog.
                    true
                })
        });
    }

    fn delete(&mut self, message: Message, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("room {}: deleting a message", self.room.name());
        // Deleting the message being edited ends the edit.
        if self
            .editing
            .as_ref()
            .is_some_and(|editing| editing.message.id == message.id)
        {
            self.cancel_edit(window, cx);
        }
        let session = self.session.clone();
        let room_id = self.room.id().to_owned();
        let message_id = message.id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = message_id.clone();
            let result =
                tokio_bridge::run(async move { session.delete(&room_id, &id).await }).await;
            _ = this.update_in(cx, |this, window, cx| match result {
                // Realtime says so too; gone at once is nicer.
                Ok(()) => this.on_message_deleted(&message_id, cx),
                Err(error) => {
                    log::warn!("couldn't delete a message: {error}");
                    window.push_notification(format!("Couldn't delete it: {error}"), cx);
                }
            });
        })
        .detach();
    }

    /// Adds your reaction `emoji` (a short name, no colons) to a message,
    /// or takes it back if it's there.
    pub fn toggle_reaction(
        &mut self,
        message_id: String,
        emoji: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = format!(":{emoji}:");
        let me = &self.my_username;
        let yours = self
            .loaded()
            .and_then(|messages| messages.iter().rev().find(|m| m.id == message_id))
            .is_some_and(|m| m.reactions.iter().any(|r| r.emoji == name && r.by(me)));
        self.react(message_id, emoji, !yours, window, cx);
    }

    /// Adds (`on`) or takes back your reaction `emoji` (a short name, no
    /// colons). Shown at once; if the server refuses, put back as it was,
    /// with a notice. Nothing to do if it's already so.
    pub fn react(
        &mut self,
        message_id: String,
        emoji: String,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The server doesn't have it yet.
        if self.is_outgoing(&message_id) {
            return;
        }
        let name = format!(":{emoji}:");
        let Some(mut message) = self
            .loaded()
            .and_then(|messages| messages.iter().rev().find(|m| m.id == message_id))
            .cloned()
        else {
            return;
        };
        let me = self.my_username.clone();
        let yours = message
            .reactions
            .iter()
            .any(|r| r.emoji == name && r.by(&me));
        if yours == on {
            log::debug!("room {}: {name} is already so", self.room.name());
            return;
        }
        log::debug!(
            "room {}: {} {name} on a message",
            self.room.name(),
            if on { "reacting with" } else { "taking back" }
        );
        reactions::set(&mut message, &name, &me, on);
        self.apply(message);
        cx.notify();

        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (id, code) = (message_id.clone(), emoji.clone());
            let result =
                tokio_bridge::run(async move { session.react(&id, &code, on).await }).await;
            let Err(error) = result else {
                // Realtime brings the server's own copy, which replaces ours.
                return;
            };
            log::warn!("couldn't react with {name}: {error}");
            _ = this.update_in(cx, |this, window, cx| {
                // Undo just this change, keeping anything that came since.
                let current = this
                    .loaded()
                    .and_then(|messages| messages.iter().rev().find(|m| m.id == message_id))
                    .cloned();
                if let Some(mut message) = current {
                    reactions::set(&mut message, &name, &me, !on);
                    this.apply(message);
                    cx.notify();
                }
                window.push_notification(format!("Couldn't react: {error}"), cx);
            });
        })
        .detach();
    }

    /// The dialog with all of a message's reactions (its "+N" chip).
    pub fn open_all_reactions(
        &mut self,
        message_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.message(&message_id).map_or(0, |m| m.reactions.len());
        log::debug!("room {}: showing all {count} reactions", self.room.name());
        let view = cx.entity();
        let emoji = self.emoji.clone();
        let list = cx.new(|cx| AllReactions::new(message_id, &view, emoji, cx));
        window.open_dialog(cx, move |dialog, _, cx| {
            dialog
                .font(crate::fonts::ui(cx))
                .title(format!("{count} reactions"))
                .w(px(440.))
                .child(list.clone())
        });
    }

    /// A loaded message, by id.
    pub fn message(&self, id: &str) -> Option<&Message> {
        self.loaded()?.iter().rev().find(|m| m.id == id)
    }

    /// Your username: reactions list who reacted by username.
    pub fn my_username(&self) -> &str {
        &self.my_username
    }

    /// Display names for the usernames reactions list: those who wrote
    /// here, by your names for them if you gave any.
    pub fn people_names(&self, cx: &App) -> HashMap<String, String> {
        let Some(messages) = self.loaded() else {
            return HashMap::new();
        };
        let overrides = self.overrides.read(cx);
        messages
            .iter()
            .map(|m| {
                let name = overrides
                    .person_name(&m.author.id)
                    .unwrap_or(timeline::author_name(m))
                    .to_owned();
                (m.author.username.clone(), name)
            })
            .collect()
    }

    /// The emoji picker, for reacting to a message with any emoji.
    pub fn pick_reaction(
        &mut self,
        message_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        log::debug!("room {}: opening the emoji picker", self.room.name());
        let view = cx.entity().downgrade();
        let picker = cx.new(|cx| {
            EmojiPicker::new(
                self.emoji.clone(),
                move |name, _, window, cx| {
                    window.close_dialog(cx);
                    let message_id = message_id.clone();
                    // Adding only: picking one that's yours already keeps it.
                    _ = view.update(cx, |view, cx| {
                        view.react(message_id, name.to_string(), true, window, cx)
                    });
                },
                window,
                cx,
            )
        });
        let content = picker.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            dialog
                .font(crate::fonts::ui(cx))
                .title("Add a reaction")
                .w(px(380.))
                .child(content.clone())
        });
        cx.defer_in(window, move |_, window, cx| {
            let search = picker.read(cx).search_focus(cx);
            search.focus(window, cx);
        });
    }

    /// Holding ⌥ Option (and nothing else) shows the reaction bar by the
    /// message under the mouse.
    fn on_modifiers(&mut self, modifiers: &Modifiers, cx: &mut Context<Self>) {
        let held = modifiers.alt && modifiers.number_of_modifiers() == 1;
        if held != self.option_held {
            log::debug!(
                "room {}: option {}",
                self.room.name(),
                if held { "held" } else { "let go" }
            );
            self.option_held = held;
            cx.notify();
        }
    }

    /// `e`: edits the message under the cursor, if it's yours.
    pub fn edit_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, message)) = self.cursor_at() else {
            return;
        };
        if message.author.id != self.my_id || message.system.is_some() {
            window.push_notification("Only your own messages can be edited.", cx);
            return;
        }
        let message = message.clone();
        self.edit(message, window, cx);
    }

    /// `dd`: deletes the message under the cursor, if it's yours (asking first).
    pub fn delete_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, message)) = self.cursor_at() else {
            return;
        };
        if message.author.id != self.my_id || message.system.is_some() {
            window.push_notification("Only your own messages can be deleted.", cx);
            return;
        }
        let message = message.clone();
        self.confirm_delete(message, window, cx);
    }

    /// Above the composer while editing: the message as it was, and ×.
    fn edit_bar(&self, editing: &Editing, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        div()
            .pb_2()
            .flex()
            .items_center()
            .gap_2()
            .child(Icon::new(IconName::Pencil).text_color(theme.muted_foreground))
            .child(div().flex_1().min_w_0().child(attachments::quote_box(
                Some("Editing".into()),
                quoted_text(&editing.message).into(),
                cx,
            )))
            .child(
                Button::new("cancel-edit")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::Close).text_color(theme.muted_foreground))
                    .tooltip("Cancel (Escape)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_edit(window, cx);
                    })),
            )
            .into_any_element()
    }

    /// What makes a message a quote of `message` on Rocket.Chat: a link to
    /// it with no label, before the text. The server turns it into the
    /// quote attachment, and every client hides the link.
    fn quote_link(&self, message: &Message) -> String {
        let server = self.session.client().server().trim_end_matches('/');
        let room = &self.room.subscription;
        let (kind, name) = match room.kind {
            RoomKind::Direct => ("direct", self.room.id()),
            RoomKind::Group => ("group", room.name.as_str()),
            _ => ("channel", room.name.as_str()),
        };
        format!("[ ]({server}/{kind}/{name}?msg={}) ", message.id)
    }

    /// Above the composer while replying or forwarding: the message, and ×.
    fn reply_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(editing) = &self.editing {
            return Some(self.edit_bar(editing, cx));
        }
        let quoting = self.replying.as_ref()?;
        let message = &quoting.message;
        let icon = if quoting.forwarded {
            IconName::Forward
        } else {
            IconName::Reply
        };
        let theme = cx.theme();
        let author = self
            .overrides
            .read(cx)
            .person_name(&message.author.id)
            .unwrap_or(timeline::author_name(message))
            .to_owned();
        Some(
            div()
                .pb_2()
                .flex()
                .items_center()
                .gap_2()
                .child(Icon::new(icon).text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().child(attachments::quote_box(
                    Some(author.into()),
                    quoted_text(message).into(),
                    cx,
                )))
                .child(
                    Button::new("cancel-reply")
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::Close).text_color(theme.muted_foreground))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_reply(cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// A trackpad gesture over a bubble. Sideways, the bubble follows the
    /// fingers either way, and letting go far enough replies to it; any
    /// other gesture is left to the list, to scroll. Says whether it took
    /// the event.
    fn on_swipe(
        &mut self,
        message: &Message,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let delta = event.delta.pixel_delta(px(20.));
        match event.touch_phase {
            TouchPhase::Started => {
                self.swipe = Some(Swipe {
                    message_id: message.id.clone(),
                    dx: 0.,
                    dy: 0.,
                    sideways: None,
                });
                false
            }
            TouchPhase::Moved => {
                let Some(swipe) = self
                    .swipe
                    .as_mut()
                    .filter(|swipe| swipe.message_id == message.id)
                else {
                    return false;
                };
                if swipe.sideways == Some(false) {
                    return false;
                }
                // Natural or not, the bubble moves with the fingers.
                let direction = if scrolling::natural() { 1. } else { -1. };
                swipe.dx += f32::from(delta.x) * direction;
                swipe.dy += f32::from(delta.y);
                if swipe.sideways.is_none() && swipe.dx.abs() + swipe.dy.abs() >= SWIPE_DECIDE {
                    swipe.sideways = Some(swipe.dx.abs() > swipe.dy.abs() * 1.5);
                }
                let sideways = swipe.sideways == Some(true);
                if sideways {
                    cx.notify();
                }
                sideways
            }
            TouchPhase::Ended => {
                let Some(swipe) = self
                    .swipe
                    .take()
                    .filter(|swipe| swipe.message_id == message.id)
                else {
                    return false;
                };
                if swipe.sideways != Some(true) {
                    return false;
                }
                if swipe.offset().abs() >= SWIPE_REPLY {
                    self.reply_to(message.clone(), window, cx);
                }
                cx.notify();
                true
            }
            _ => {
                if self.swipe.take().is_some() {
                    cx.notify();
                }
                false
            }
        }
    }

    fn loaded(&self) -> Option<&Rc<Vec<Message>>> {
        match &self.messages {
            Messages::Loaded { messages, .. } => Some(messages),
            Messages::Loading { .. } | Messages::Failed(_) => None,
        }
    }

    /// The message under vim mode's cursor, and where it is.
    fn cursor_at(&self) -> Option<(usize, &Message)> {
        let id = self.cursor.as_deref()?;
        self.loaded()?
            .iter()
            .enumerate()
            .find(|(_, message)| message.id == id)
    }

    /// Vim mode's normal mode began: the cursor starts on the newest
    /// message, unless it's somewhere already.
    pub fn start_cursor(&mut self, cx: &mut Context<Self>) {
        if self.cursor_at().is_none() {
            self.move_cursor(Move::Last, cx);
        }
    }

    /// Moves vim mode's cursor, scrolling it into view.
    pub fn move_cursor(&mut self, to: Move, cx: &mut Context<Self>) {
        let current = self.cursor_at().map(|(index, _)| index);
        let Some(messages) = self.loaded().cloned() else {
            return;
        };
        let Some(last) = messages.len().checked_sub(1) else {
            return;
        };
        // Rows are one below their message (row 0 is the top row).
        let index = match to {
            Move::Down => current.map_or(last, |index| (index + 1).min(last)),
            Move::Up => current.map_or(last, |index| index.saturating_sub(1)),
            Move::First => 0,
            Move::Last => last,
            Move::HalfPageDown | Move::HalfPageUp => {
                let half = self.list.viewport_bounds().size.height / 2.;
                self.list.scroll_by(if to == Move::HalfPageDown {
                    half
                } else {
                    -half
                });
                // The cursor follows: to the message now at the top.
                let top = self.list.logical_scroll_top().item_ix;
                top.saturating_sub(1).min(last)
            }
        };
        match to {
            Move::HalfPageDown | Move::HalfPageUp => {}
            Move::Last => self.list.scroll_to_end(),
            Move::First => self.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            }),
            Move::Down | Move::Up => self.list.scroll_to_reveal_item(index + 1),
        }
        log::debug!("room {}: vim cursor {to:?}, to {index}", self.room.name());
        self.cursor = Some(messages[index].id.clone());
        cx.notify();
    }

    /// `r`: replies to the message under the cursor.
    pub fn reply_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, message)) = self.cursor_at() else {
            return;
        };
        if message.system.is_some() {
            return;
        }
        let message = message.clone();
        self.reply_to(message, window, cx);
    }

    /// `f`: the message under the cursor, to forward (the workspace asks where).
    pub fn forward_at_cursor(&self) -> Option<Forward> {
        let (_, message) = self.cursor_at()?;
        if message.system.is_some() {
            return None;
        }
        Some(self.forward_of(message.clone()))
    }

    /// `y`: copies the message's text under the cursor.
    pub fn copy_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, message)) = self.cursor_at() else {
            return;
        };
        let message = message.clone();
        copy_text(&message, window, cx);
    }

    /// `o`: opens the first link in the message under the cursor, or else
    /// its first attachment.
    pub fn open_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, message)) = self.cursor_at() else {
            return;
        };
        let message = message.clone();
        if let Some(link) = message.link_previews().into_iter().next() {
            log::debug!("room {}: opening a message's link", self.room.name());
            cx.open_url(&link.url);
        } else if !attachments::open_first(&message, &self.attachments, window, cx) {
            window.push_notification("Nothing to open in this message.", cx);
        }
    }

    /// Enter: what the message under the cursor answers (what it quotes,
    /// or its thread's start), for the workspace to go to.
    pub fn jump_target_at_cursor(&self) -> Option<JumpTarget> {
        let (_, message) = self.cursor_at()?;
        let quoted = message.attachments().into_iter().find_map(|attachment| {
            let Attachment::Quote(quote) = attachment else {
                return None;
            };
            quote.message_link
        });
        match (quoted, message.thread_id.clone()) {
            (Some(link), _) => Some(JumpTarget::Link(link)),
            (None, Some(parent)) => Some(JumpTarget::Here(parent)),
            (None, None) => None,
        }
    }

    /// Opens the find bar (Cmd+F), or puts the focus back in it with what's
    /// typed selected, to type afresh.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &self.find {
            find.input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
            return;
        }
        log::debug!("room {}: find bar opened", self.room.name());
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(format!("Find in {}", self.shown_name(cx)))
        });
        let _input_events = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            match event {
                InputEvent::Change => this.find_changed(window, cx),
                // Enter goes back in time (up, as ⌃ does), from the newest
                // match; Shift+Enter forward (down, as ⌄). In vim mode it's
                // vim's: the match shown as you typed is kept, and the field
                // is left for normal mode, where `n` and `N` go on.
                InputEvent::PressEnter { shift, .. } => {
                    if !Settings::get(cx).vim_mode {
                        this.find_step(!shift, window, cx);
                        return;
                    }
                    if !this.find_at_match() {
                        this.find_step(!shift, window, cx);
                    }
                    log::debug!("room {}: find bar left for normal mode", this.room.name());
                    // With nothing focused, normal mode takes the focus
                    // (see the workspace's render).
                    window.blur(cx);
                }
                _ => {}
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.find = Some(Find {
            input,
            regex: false,
            query: None,
            results: Found::Nothing,
            _search: None,
            _input_events,
        });
        cx.notify();
    }

    /// Escape or ✕: closes the find bar, its marks going with it, and the
    /// focus goes back to the composer. Escape in vim's normal mode closes
    /// it too, staying in normal mode.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_find(true, window, cx);
    }

    pub fn close_find_in_normal_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_find(false, window, cx);
    }

    fn end_find(&mut self, to_composer: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            log::debug!("room {}: find bar closed", self.room.name());
            if to_composer {
                self.focus_composer(window, cx);
            }
            cx.notify();
        }
    }

    /// The regex checkbox: what's typed is searched for again, the other
    /// way, and the focus goes back to the field.
    fn toggle_find_regex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.regex = !find.regex;
            log::debug!(
                "room {}: find bar regex {}",
                self.room.name(),
                if find.regex { "on" } else { "off" }
            );
            let input = find.input.clone();
            self.find_changed(window, cx);
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// What's typed changed (or how it's read): marks it at once, and asks
    /// the server once typing pauses. The newest match is gone to.
    fn find_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let typed = find.input.read(cx).value().to_string();
        find._search = None;
        let query = match find::query(&typed, find.regex) {
            Ok(Some(query)) => Rc::new(query),
            Ok(None) => {
                find.query = None;
                find.results = Found::Nothing;
                cx.notify();
                return;
            }
            Err(error) => {
                log::debug!("room {}: find bar: not a regex: {error}", self.room.name());
                find.query = None;
                find.results = Found::NotRegex(error.into());
                cx.notify();
                return;
            }
        };
        find.query = Some(query.clone());
        find.results = Found::Searching;
        let session = self.session.clone();
        let room_id = self.room.id().to_owned();
        let name = self.room.name().to_owned();
        find._search = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(FIND_PAUSE).await;
            log::debug!("room {name}: searching the server");
            let server = query.server.clone();
            let result =
                tokio_bridge::run(
                    async move { session.search(&room_id, &server, FIND_LIMIT, 0).await },
                )
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                let Some(find) = &mut this.find else {
                    return;
                };
                match result {
                    Ok(messages) => {
                        let more = messages.len() == FIND_LIMIT;
                        // Thread replies only in their thread aren't in the
                        // room's history, so they can't be gone to here.
                        let ids: Vec<String> = messages
                            .into_iter()
                            .filter(|m| m.thread_id.is_none() || m.also_in_room)
                            .map(|m| m.id)
                            .collect();
                        log::debug!(
                            "room {name}: found {}{}",
                            ids.len(),
                            if more { " (or more)" } else { "" }
                        );
                        find.results = Found::Messages {
                            ids,
                            at: None,
                            more,
                        };
                        this.find_step(true, window, cx);
                    }
                    Err(error) => {
                        log::warn!("room {name}: search failed: {error}");
                        find.results = Found::Failed(error.to_string().into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether the find bar has gone to one of its matches.
    fn find_at_match(&self) -> bool {
        matches!(
            &self.find,
            Some(Find {
                results: Found::Messages { at: Some(_), .. },
                ..
            })
        )
    }

    /// To the next match back in time (`older`) or forward, from the one
    /// gone to last; the first time, the newest. (Also vim's `n` and `N`;
    /// nothing with the find bar closed.)
    pub fn find_step(&mut self, older: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Find {
            results: Found::Messages { ids, at, .. },
            ..
        }) = &mut self.find
        else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let next = match *at {
            None => 0,
            Some(at) if older => (at + 1).min(ids.len() - 1),
            Some(at) => at.saturating_sub(1),
        };
        if *at == Some(next) {
            return;
        }
        *at = Some(next);
        let id = ids[next].clone();
        log::debug!(
            "room {}: find bar at match {} of {}",
            self.room.name(),
            next + 1,
            ids.len()
        );
        self.go_to_message(id, window, cx);
        cx.notify();
    }

    /// The find bar, under the header: the field, with how many were found
    /// in it, then the regex checkbox, older (up), newer (down) and close.
    fn find_bar(&self, find: &Find, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (count, problem): (SharedString, bool) = match &find.results {
            Found::Nothing => ("".into(), false),
            Found::Searching => ("Searching…".into(), false),
            Found::Messages { ids, .. } if ids.is_empty() => ("No results".into(), false),
            Found::Messages { ids, at, more } => {
                let total = format!("{}{}", ids.len(), if *more { "+" } else { "" });
                let count = match at {
                    Some(at) => format!("{} of {total}", at + 1),
                    None => format!("{total} found"),
                };
                (count.into(), false)
            }
            Found::Failed(_) => ("Search failed".into(), true),
            Found::NotRegex(_) => ("Not a valid regex".into(), true),
        };
        // Why it failed, on hover: the server's or the regex's own words.
        let why = match &find.results {
            Found::Failed(why) | Found::NotRegex(why) => Some(why.clone()),
            _ => None,
        };
        let can_step = matches!(&find.results, Found::Messages { ids, .. } if !ids.is_empty());
        let suffix = div().flex().items_center().gap_1().child(
            div()
                .id("find-count")
                .text_xs()
                .whitespace_nowrap()
                .text_color(if problem {
                    theme.danger
                } else {
                    theme.muted_foreground
                })
                .child(count)
                .when_some(why, |count, why| {
                    count.tooltip(move |window, cx| Tooltip::new(why.clone()).build(window, cx))
                }),
        );
        div()
            .key_context("Find")
            .on_action(cx.listener(|this, _: &CloseFind, window, cx| this.close_find(window, cx)))
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .px_4()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&find.input)
                        .small()
                        .prefix(Icon::new(IconName::Search).text_color(theme.muted_foreground))
                        .suffix(suffix),
                ),
            )
            .child(
                div().pl_2().pr_1().child(
                    Checkbox::new("find-regex")
                        .small()
                        .label("Regex")
                        .checked(find.regex)
                        .tooltip("Read what's typed as a regular expression")
                        .on_click(cx.listener(|this, _: &bool, window, cx| {
                            this.toggle_find_regex(window, cx)
                        })),
                ),
            )
            // Up the screen is back in time, as the messages go.
            .child(
                Button::new("find-older")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronUp)
                    .tooltip("Older (Enter)")
                    .disabled(!can_step)
                    .on_click(cx.listener(|this, _, window, cx| this.find_step(true, window, cx))),
            )
            .child(
                Button::new("find-newer")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronDown)
                    .tooltip("Newer (Shift+Enter)")
                    .disabled(!can_step)
                    .on_click(cx.listener(|this, _, window, cx| this.find_step(false, window, cx))),
            )
            .child(
                Button::new("find-close")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .tooltip("Close (Escape)")
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            )
            .into_any_element()
    }

    /// Scrolls to the message with this ID and outlines it, loading older
    /// messages until it turns up (or the room's start, or a limit).
    pub fn go_to_message(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("room {}: going to a message", self.room.name());
        self.seeking = Some(id);
        self.seek_pages = 0;
        self.seek(Some(window), cx);
    }

    /// Carries on with `seeking`: after a load, and when asked to go.
    fn seek(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(target) = self.seeking.clone() else {
            return;
        };
        // Still loading the latest: this runs again once they're in.
        let Messages::Loaded { messages, older } = &self.messages else {
            return;
        };
        if let Some(index) = messages.iter().position(|m| m.id == target) {
            self.seeking = None;
            // In vim mode, the cursor goes there too.
            if self.cursor.is_some() {
                self.cursor = Some(target);
            }
            return self.reveal(index, cx);
        }
        match older {
            Older::More if self.seek_pages < SEEK_PAGES => {
                self.seek_pages += 1;
                // From the cache, at once (so look again now); from the
                // server, later (the load looks again when it's in).
                self.load_older(cx);
                self.seek(window, cx);
            }
            Older::Loading { .. } => {}
            _ => {
                log::debug!("room {}: the message wasn't found", self.room.name());
                self.seeking = None;
                if let Some(window) = window {
                    window.push_notification(
                        "Couldn't find that message: it may have been deleted, or be very far back.",
                        cx,
                    );
                }
            }
        }
    }

    /// Scrolls to the message at `index` and outlines it for a moment:
    /// where clicking a thread reply's quote goes, and the find bar.
    fn reveal(&mut self, index: usize, cx: &mut Context<Self>) {
        let Messages::Loaded { messages, .. } = &self.messages else {
            return;
        };
        let Some(message) = messages.get(index) else {
            return;
        };
        log::debug!("room {}: jumping to message {index}", self.room.name());
        // Following the newest message would put the list straight back
        // at the bottom (as it is in a room just opened, not scrolled yet).
        // Paused, it follows again once back there.
        self.list.pause_following_tail();
        // Rows are one below their message (row 0 is the top row).
        self.list.scroll_to_reveal_item(index + 1);
        self.flash = Some(message.id.clone());
        self._flash = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            _ = this.update(cx, |this, cx| {
                this.flash = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether the newest message is more than a screen below what's shown,
    /// from the list's last layout. Shows or hides the "Jump to present"
    /// tab when that changes; back at the bottom, nothing is unseen.
    fn check_away(&mut self, cx: &mut Context<Self>) {
        let height = self.list.viewport_bounds().size.height;
        // How far the list could still scroll down. (The offset is how far
        // it's scrolled from the top, as a negative.)
        let below =
            self.list.max_offset_for_scrollbar().y + self.list.scroll_px_offset_for_scrollbar().y;
        let away =
            matches!(self.messages, Messages::Loaded { .. }) && height > px(0.) && below > height;
        if away != self.away {
            log::debug!(
                "room {}: {}",
                self.room.name(),
                if away {
                    "scrolled up, showing Jump to present"
                } else {
                    "back at the present"
                }
            );
            self.set_away(away, cx);
        }
    }

    /// Shows or hides the tab. Hiding it lets it sink away first, unless
    /// motion's reduced; showing it again stops that.
    fn set_away(&mut self, away: bool, cx: &mut Context<Self>) {
        // The count starts afresh each time the tab shows. (Not cleared on
        // leaving, so the tab doesn't change as it sinks.)
        if away {
            self.tab_leaving = None;
            if !self.away {
                self.unseen = 0;
            }
        } else {
            if self.away && !cx.reduce_motion() {
                self.tab_leaving = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(TAB_SLIDE).await;
                    _ = this.update(cx, |this, cx| {
                        this.tab_leaving = None;
                        cx.notify();
                    });
                }));
            }
        }
        self.away = away;
        cx.notify();
    }

    /// The tab's click: straight to the newest message, which the list
    /// then follows again.
    fn jump_to_present(&mut self, cx: &mut Context<Self>) {
        log::debug!(
            "room {}: jumping to the present ({} unseen)",
            self.room.name(),
            self.unseen
        );
        self.list.scroll_to_end();
        self.set_away(false, cx);
    }

    /// A new message in this room, or a change to one we may have.
    pub fn on_message(&mut self, message: Message, window: &Window, cx: &mut Context<Self>) {
        // Someone else wrote and the user is looking: that's read. (Not
        // looking: it's read when they come back; see `_window_activation`.)
        let new = !self.has_message(&message.id);
        if new && message.author.id != self.my_id && window.is_window_active() {
            self.mark_read(cx);
        }
        if new && message.author.id != self.my_id && self.away {
            self.unseen += 1;
            log::debug!(
                "room {}: a message while scrolled up, {} unseen",
                self.room.name(),
                self.unseen
            );
        }
        match &mut self.messages {
            Messages::Loading { early, .. } => early.push(message),
            Messages::Loaded { .. } => {
                self.take_in(vec![message]);
                self.want_avatars(cx);
                cx.notify();
            }
            // Retrying will fetch it.
            Messages::Failed(_) => {}
        }
    }

    fn has_message(&self, id: &str) -> bool {
        match &self.messages {
            Messages::Loaded { messages, .. } => messages.iter().rev().any(|m| m.id == id),
            Messages::Loading { early, .. } => early.iter().any(|m| m.id == id),
            Messages::Failed(_) => false,
        }
    }

    /// A message was deleted outright (not just left as a placeholder).
    pub fn on_message_deleted(&mut self, message_id: &str, cx: &mut Context<Self>) {
        self.cache.remove_message(message_id);
        let Messages::Loaded { messages, .. } = &mut self.messages else {
            return;
        };
        if let Some(index) = messages.iter().rposition(|m| m.id == message_id) {
            Rc::make_mut(messages).remove(index);
            // Rows are one below their message (row 0 is the top row).
            self.list.splice(index + 1..index + 2, 0);
            // The next message may now need its own header.
            self.list.remeasure_items(index + 1..index + 2);
            cx.notify();
        }
    }

    /// Puts `message` in the loaded list: replaced if we have it, else
    /// inserted in time order. The list keeps following the newest message
    /// if it was at the bottom, or stays put if scrolled up.
    fn apply(&mut self, message: Message) {
        let Messages::Loaded { messages, .. } = &mut self.messages else {
            return;
        };
        // `make_mut` copies the list only if the last render still holds it.
        let messages = Rc::make_mut(messages);
        match timeline::place(messages, &message) {
            Place::Replace(index) => {
                messages[index] = message;
                self.list.remeasure_items(index + 1..index + 2);
            }
            Place::Insert(index) => {
                messages.insert(index, message);
                self.list.splice(index + 1..index + 1, 1);
                // The message after it may now continue its group.
                self.list.remeasure_items(index + 2..index + 3);
            }
        }
    }

    /// The room's name as shown: yours for it (or its person), if any.
    fn shown_name(&self, cx: &App) -> String {
        self.overrides
            .read(cx)
            .room_name(&self.room, &self.my_id)
            .unwrap_or(self.room.name())
            .to_owned()
    }

    /// The room's dialog: your own name and picture for its person (a DM)
    /// or for the group, on this computer only.
    fn edit_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(subject) = Subject::of(&self.room, &self.my_id) else {
            return;
        };
        if window.has_active_dialog(cx) {
            return;
        }
        log::debug!(
            "room {}: opening its dialog for {subject:?}",
            self.room.name()
        );
        let server_name = self.room.name().to_owned();
        let yours = self
            .overrides
            .read(cx)
            .name(&subject)
            .unwrap_or_default()
            .to_owned();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(server_name.clone())
                .default_value(yours)
        });
        // Saved as it's typed; a blank name goes back to the server's.
        let overrides = self.overrides.clone();
        let edited = subject.clone();
        self._name_edit = Some(cx.subscribe(&input, move |_, input, event, cx| {
            if let InputEvent::Change = event {
                let name = input.read(cx).value();
                let saved = overrides.update(cx, |overrides, cx| {
                    overrides.set_name(&edited, Some(&name), cx)
                });
                if let Err(error) = saved {
                    log::warn!("couldn't save your name for them: {error}");
                }
            }
        }));
        self.picture_error = None;

        let view = cx.entity().downgrade();
        let overrides = self.overrides.clone();
        let avatars = self.avatars.clone();
        let focus = input.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            let form = RoomForm {
                subject: &subject,
                server_name: &server_name,
                input: &input,
                overrides: overrides.read(cx),
                avatars: avatars.read(cx),
                picture_error: view.read(cx).picture_error.clone(),
                view: view.downgrade(),
                edits: overrides.clone(),
            };
            dialog
                .font(crate::fonts::ui(cx))
                .title(server_name.clone())
                .w(px(420.))
                .min_h_0()
                .child(form.render(cx))
        });
        cx.defer_in(window, move |_, window, cx| {
            focus.focus_handle(cx).focus(window, cx)
        });
    }

    /// The dialog's Choose…: a file picker; the picture is shrunk and kept
    /// (`Overrides::set_picture`), or the dialog says why not.
    fn choose_picture(&mut self, subject: Subject, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use as picture".into()),
        });
        let overrides = self.overrides.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let Ok(saving) = cx.update(|_, cx| {
                overrides.update(cx, |overrides, cx| {
                    overrides.set_picture(&subject, path, cx)
                })
            }) else {
                return;
            };
            let result = saving.await;
            if let Err(why) = &result {
                log::debug!("picture refused: {why}");
            }
            _ = this.update(cx, |this, cx| {
                this.picture_error = result.err();
                cx.notify();
            });
        })
        .detach();
    }

    /// The workspace says the DM's other person's status.
    pub fn set_status(&mut self, status: Option<UserStatus>, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.notify();
        }
    }

    pub fn room(&self) -> &RoomEntry {
        &self.room
    }

    pub fn room_id(&self) -> &str {
        self.room.id()
    }

    /// Fetches the latest messages again.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.messages = Messages::Loading {
            _task: Self::fetch_latest(self.session.clone(), &self.room, cx),
            early: Vec::new(),
        };
        cx.notify();
    }

    /// Fetches the latest messages; they replace whatever's shown.
    fn fetch_latest(session: Session, room: &RoomEntry, cx: &mut Context<Self>) -> Task<()> {
        let room_id = room.id().to_owned();
        let kind = room.subscription.kind;
        cx.spawn(async move |this, cx| {
            let result =
                tokio_bridge::run(async move { session.history(&room_id, kind, PAGE, None).await })
                    .await;

            _ = this.update(cx, |this, cx| {
                let early = match &mut this.messages {
                    Messages::Loading { early, .. } => std::mem::take(early),
                    _ => Vec::new(),
                };
                this.messages = match result {
                    Ok(mut messages) => {
                        log::debug!(
                            "room {}: fetched the latest {} from the server",
                            this.room.name(),
                            messages.len()
                        );
                        // The server sends newest first; the list wants oldest first.
                        messages.reverse();
                        // A fresh start for the stored copy too.
                        this.cache.replace_room(this.room.id(), &messages);
                        this.list.reset(messages.len() + 1);
                        Messages::Loaded {
                            messages: Rc::new(messages),
                            older: Older::More,
                        }
                    }
                    Err(error) => {
                        Messages::Failed(format!("Couldn't load messages: {error}").into())
                    }
                };
                // Those the history already had are simply replaced.
                this.take_in(early);
                this.show_outgoing();
                this.want_avatars(cx);
                this.seek(None, cx);
                cx.notify();
            });
        })
    }

    /// Fetches the page before the oldest message we have, unless that's
    /// under way, failed (see [`Self::retry_older`]) or there's nothing more.
    fn load_older(&mut self, cx: &mut Context<Self>) {
        let Messages::Loaded { messages, older } = &mut self.messages else {
            return;
        };
        let (Older::More, Some(oldest)) = (&older, messages.first()) else {
            return;
        };

        let before = oldest.sent_at;
        let room_id = self.room.id().to_owned();
        // From the disk if it has them: no waiting, no network.
        let stored = self.cache.before(&room_id, before, PAGE);
        if !stored.is_empty() {
            log::debug!(
                "room {}: {} older from the cache",
                self.room.name(),
                stored.len()
            );
            self.prepend(stored);
            self.want_avatars(cx);
            return cx.notify();
        }
        if self.cache.stored_room(&room_id).at_start {
            log::debug!(
                "room {}: the cache says this is the start",
                self.room.name()
            );
            *older = Older::Start;
            self.list.remeasure_items(0..1);
            return cx.notify();
        }

        log::debug!("room {}: fetching older from the server", self.room.name());
        let session = self.session.clone();
        let kind = self.room.subscription.kind;
        let task = cx.spawn(async move |this, cx| {
            let result = tokio_bridge::run(async move {
                session.history(&room_id, kind, PAGE, Some(before)).await
            })
            .await;

            _ = this.update(cx, |this, cx| {
                match result {
                    Ok(mut page) => {
                        // The library's promise: empty means nothing older.
                        // The cache notes that too.
                        page.reverse();
                        this.cache.add_older(this.room.id(), &page);
                        if page.is_empty() {
                            if let Messages::Loaded { older, .. } = &mut this.messages {
                                *older = Older::Start;
                            }
                        } else {
                            this.prepend(page);
                        }
                    }
                    Err(error) => {
                        if let Messages::Loaded { older, .. } = &mut this.messages {
                            *older = Older::Failed(
                                format!("Couldn't load older messages: {error}").into(),
                            );
                        }
                    }
                }
                // Row 0 now says something else.
                this.list.remeasure_items(0..1);
                this.want_avatars(cx);
                this.seek(None, cx);
                cx.notify();
            });
        });
        *older = Older::Loading {
            _task: Rc::new(task),
        };
        self.list.remeasure_items(0..1);
        cx.notify();
    }

    /// Puts a page of older messages (oldest first) above what's loaded.
    fn prepend(&mut self, mut page: Vec<Message>) {
        let Messages::Loaded { messages, older } = &mut self.messages else {
            return;
        };
        let count = page.len();
        page.extend(messages.iter().cloned());
        *messages = Rc::new(page);
        *older = Older::More;
        // New rows go in just below row 0. The list keeps its place, so
        // what you're reading doesn't move.
        self.list.splice(1..1, count);
        // Row 0 now says something else.
        self.list.remeasure_items(0..1);
    }

    fn retry_older(&mut self, cx: &mut Context<Self>) {
        if let Messages::Loaded { older, .. } = &mut self.messages {
            *older = Older::More;
            self.load_older(cx);
        }
    }

    /// The scrolling list of messages, with what's above them in row 0.
    fn message_list(
        &self,
        messages: &Rc<Vec<Message>>,
        older: &Older,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let messages = messages.clone();
        let older = older.clone();
        let this = cx.entity().downgrade();
        let avatars = self.avatars.clone();
        let attachments = self.attachments.clone();
        let overrides = self.overrides.clone();
        let emoji = self.emoji.clone();
        let previews = self.previews.clone();
        let my_id = self.my_id.clone();
        let my_username = self.my_username.clone();
        let option_held = self.option_held;
        let outgoing = Rc::new(self.out_statuses());
        // Display names for reactions' usernames, if anything has reactions.
        let people: Rc<HashMap<String, String>> =
            Rc::new(if messages.iter().any(|m| !m.reactions.is_empty()) {
                self.people_names(cx)
            } else {
                HashMap::new()
            });
        let flash = self.flash.clone();
        // The find bar's search, its matches marked.
        let finding = self.find.as_ref().and_then(|find| find.query.clone());
        // Vim mode's cursor, in normal mode only.
        let cursor = self.vim.filter(|normal| *normal).and(self.cursor.clone());
        // The bubble being swiped, and how far it's followed the fingers.
        let swiping = self
            .swipe
            .as_ref()
            .map(|swipe| (swipe.message_id.clone(), swipe.offset()));
        // In a DM it's plain who wrote: no names on bubbles.
        let names = self.room.subscription.kind != RoomKind::Direct;
        let today = Timestamp::now()
            .to_zoned_datetime(TimeZone::system())
            .date();
        // Called only for the rows on screen (plus a margin), so a long
        // history costs nothing until it's scrolled to.
        list(self.list.clone(), move |index, _, cx| {
            let Some(index) = index.checked_sub(1) else {
                return top_row(&older, this.clone(), cx);
            };
            match messages.get(index) {
                Some(message) => {
                    let previous = index.checked_sub(1).and_then(|i| messages.get(i));
                    let next = messages.get(index + 1);
                    let mine = message.author.id == my_id;
                    let answers = message.thread_id.as_deref().map(|parent_id| {
                        parent_quote(&messages, parent_id, overrides.read(cx), this.clone(), cx)
                    });
                    // Yours, on its way: nothing to do with it yet but
                    // retry or delete it, if it wasn't sent.
                    let out = outgoing.get(&message.id).copied();
                    let status = out.and_then(|out| out_status(out, &message.id, this.clone(), cx));
                    // Anything someone wrote can be answered; events can't.
                    let can_reply = message.system.is_none() && out.is_none();
                    let offset = swiping
                        .as_ref()
                        .filter(|(id, _)| *id == message.id)
                        .map_or(0., |(_, offset)| *offset);
                    let reacted = reactions::chips(
                        message,
                        mine,
                        &my_username,
                        &people,
                        emoji.read(cx),
                        this.clone(),
                        cx,
                    );
                    // Only events can't be reacted to.
                    let quick = (option_held && can_reply)
                        .then(|| reactions::quick_bar(message, &my_username, this.clone(), cx));
                    let row = bubble_row(
                        message,
                        status,
                        answers,
                        reacted,
                        quick,
                        flash.as_deref() == Some(message.id.as_str())
                            || cursor.as_deref() == Some(message.id.as_str()),
                        previous,
                        next,
                        mine,
                        names,
                        avatars.read(cx),
                        overrides.read(cx),
                        emoji.read(cx),
                        previews.read(cx),
                        &attachments,
                        finding.as_ref().map(|query| &query.pattern),
                        today,
                        cx,
                    );
                    if can_reply {
                        let row = swipeable(row, message, offset, this.clone(), cx);
                        with_menu(row, message, mine, this.clone())
                    } else {
                        row
                    }
                }
                None => div().into_any_element(),
            }
        })
        .flex_1()
        .into_any_element()
    }
}

/// Asks for the pictures `messages` need from our own server: their
/// writers' avatars, the pictures sent in them, and the custom emoji in
/// them or reacted with. Those already here (or tried) aren't asked for
/// again. (Link previews' pictures, from other servers, are asked for by
/// an open room only.)
pub fn want_pictures(
    messages: &[Message],
    avatars: &Entity<Avatars>,
    attachments: &Entity<Attachments>,
    emoji: &Entity<CustomEmojis>,
    cx: &mut App,
) {
    avatars.update(cx, |avatars, cx| {
        avatars.want(messages.iter().map(|m| m.author.username.as_str()), cx)
    });
    attachments.update(cx, |attachments, cx| attachments.want(messages.iter(), cx));
    let codes: Vec<String> = messages
        .iter()
        .filter_map(Message::markup)
        .flat_map(|blocks| formatting::emoji_codes(&blocks))
        // And those reacted with.
        .chain(messages.iter().flat_map(reactions::custom_codes))
        .collect();
    emoji.update(cx, |emoji, cx| emoji.want(codes, cx));
}

impl Render for RoomView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Scrolling by keys, or to a quoted message, isn't the list's own
        // scrolling, which its handler hears: once this frame's laid out,
        // see whether it left the present.
        let this = cx.entity().downgrade();
        window.on_next_frame(move |_, cx| {
            _ = this.update(cx, |this, cx| this.check_away(cx));
        });
        self.vim = Settings::get(cx).vim_mode.then(|| {
            !self
                .composer
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        });
        let header = div()
            .h(TOP_BAR_HEIGHT)
            .flex_none()
            .px_4()
            .border_b_1()
            .border_color(cx.theme().border)
            .flex()
            .items_center()
            .gap_2()
            // The room's kind, as in the sidebar: # or @, in the name's
            // colour, or a DM's person's status colour.
            .child(
                div()
                    .id("room-title")
                    .flex()
                    .items_center()
                    .gap_2()
                    // Padded for its hover, and moved back as far, so the
                    // icon stays where it was.
                    .ml(px(-8.))
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .child(
                        Icon::new(kind_icon(self.room.subscription.kind)).when_some(
                            self.status
                                .and_then(|status| theme::status_color(status, cx)),
                            |icon, color| icon.text_color(color),
                        ),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.shown_name(cx)),
                    )
                    // People and group chats can have your own name and
                    // picture; not your note to self or group DMs.
                    .when(Subject::of(&self.room, &self.my_id).is_some(), |title| {
                        title
                            .cursor_pointer()
                            .hover(|title| title.bg(cx.theme().secondary))
                            .on_click(cx.listener(|this, _, window, cx| this.edit_room(window, cx)))
                    }),
            )
            .children(match &self.following {
                Following::Failed(error) => Some(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(error.clone()),
                ),
                Following::Off | Following::Starting { .. } | Following::On => None,
            })
            .child(div().flex_1())
            // Finding in the room, at its right: the room finder's glass is
            // the sidebar's, over the rooms; this one is over the messages.
            // Lit while the bar's open; clicked again, it closes it. As far
            // from the window's edge as the sidebar's is from the sidebar's
            // (its bar has 12 px at the sides, this one 16).
            .child(
                div().mr(px(-4.)).child(
                    Button::new("find-in-room")
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::Search).text_color(cx.theme().muted_foreground))
                        .selected(self.find.is_some())
                        .tooltip(if cfg!(target_os = "macos") {
                            "Find in this room (⌘F)"
                        } else {
                            "Find in this room (Ctrl+F)"
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.find.is_some() {
                                this.close_find(window, cx);
                            } else {
                                this.open_find(window, cx);
                            }
                        })),
                ),
            );

        let body = match &self.messages {
            Messages::Loading { .. } => centered(Label::new("Loading messages…")),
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
            Messages::Loaded { messages, .. } if messages.is_empty() => {
                centered(Label::new("No messages yet"))
            }
            Messages::Loaded { messages, older } => self.message_list(messages, older, cx),
        };

        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            // ⌥ Option, pressed or let go. Heard only along the focus's
            // path, and focus may be nowhere (after a menu closes, say), so
            // the mouse moving says too: it's moving to hover a message.
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                this.on_modifiers(&event.modifiers, cx)
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.on_modifiers(&event.modifiers, cx)
            }))
            // Files dropped anywhere on the room wait above the composer.
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().drop_target))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.attach(
                    paths
                        .paths()
                        .iter()
                        .filter_map(|path| Pending::from_path(path)),
                    cx,
                );
                this.focus_composer(window, cx);
            }))
            .child(header)
            .children(self.find.as_ref().map(|find| self.find_bar(find, cx)))
            .child(body)
            .child(self.composer(cx))
    }
}

impl Drop for RoomView {
    /// Stops following the room once it's closed. (Should this happen while
    /// still `Starting`, the late subscription only brings events nobody
    /// shows: the workspace hands messages to the open room only.)
    fn drop(&mut self) {
        if let Some(realtime) = &self.realtime {
            realtime.unsubscribe_room(self.room.id());
        }
    }
}

/// Row 0: what's above the oldest message.
fn top_row(older: &Older, this: WeakEntity<RoomView>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let row = div()
        .px_4()
        .py_3()
        .flex()
        .justify_center()
        .items_center()
        .gap_2()
        .text_sm()
        .text_color(muted);
    match older {
        Older::More => row.into_any_element(),
        Older::Loading { .. } => row.child("Loading older messages…").into_any_element(),
        Older::Start => row
            .child("This is the start of the conversation.")
            .into_any_element(),
        Older::Failed(error) => {
            row.child(div().text_color(cx.theme().danger).child(error.clone()))
                .child(Button::new("retry-older").ghost().label("Retry").on_click(
                    move |_, _, cx| {
                        _ = this.update(cx, |this, cx| this.retry_older(cx));
                    },
                ))
                .into_any_element()
        }
    }
}

/// A message's text as a quote shows it: what it says, else what it is.
fn quoted_text(message: &Message) -> String {
    match timeline::body(message) {
        Body::Removed => "Message removed".to_owned(),
        _ if !message.shown_text().trim().is_empty() => message.shown_text().to_owned(),
        _ if message
            .attachments()
            .iter()
            .any(|a| matches!(a, Attachment::Quote(_))) =>
        {
            "A quote".to_owned()
        }
        _ if message.attachment_count() > 0 => "An attachment".to_owned(),
        _ => String::new(),
    }
}

/// Where Enter on a message goes.
pub enum JumpTarget {
    /// A message in this room, by ID (a thread's start).
    Here(String),
    /// A quote's link, perhaps to another room.
    Link(String),
}

/// Copies a message's text (`y`, or its menu).
fn copy_text(message: &Message, window: &mut Window, cx: &mut App) {
    let text = message.shown_text().to_owned();
    if text.is_empty() {
        window.push_notification("This message has no text to copy.", cx);
        return;
    }
    log::debug!("copied a message");
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    window.push_notification("Copied.", cx);
}

/// One of your messages being edited.
#[derive(Clone)]
struct Editing {
    message: Message,
    /// What comes before its shown text (a quote link), kept as it is.
    prefix: String,
    /// What was in the composer before, to put back afterwards.
    draft: String,
}

/// A message's right-click menu: reply, forward and copy; edit and delete
/// too for your own.
fn with_menu(
    row: AnyElement,
    message: &Message,
    mine: bool,
    view: WeakEntity<RoomView>,
) -> AnyElement {
    let message = message.clone();
    div()
        .id(ElementId::Name(format!("{}-menu", message.id).into()))
        .child(row)
        .context_menu(move |menu, _, _| {
            let item = |label: &'static str, icon: IconName| {
                PopupMenuItem::new(label).icon(Icon::new(icon))
            };
            let on = |act: fn(&mut RoomView, Message, &mut Window, &mut Context<RoomView>)| {
                let (view, message) = (view.clone(), message.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let message = message.clone();
                    _ = view.update(cx, |view, cx| act(view, message, window, cx));
                }
            };
            let forward = {
                let (view, message) = (view.clone(), message.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    if let Some(view) = view.upgrade() {
                        let forward = view.read(cx).forward_of(message.clone());
                        crate::workspace::forward(forward, window, cx);
                    }
                }
            };
            let copy = {
                let message = message.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    copy_text(&message, window, cx)
                }
            };
            // Something to save: the first picture or file, if there's one.
            let save = attachments::first_file(&message).map(|file| {
                let view = view.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    if let Some(view) = view.upgrade() {
                        let store = view.read(cx).attachments.clone();
                        attachments::save_as(file.clone(), store, window, cx);
                    }
                }
            });
            let pick = {
                let (view, message_id) = (view.clone(), message.id.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let message_id = message_id.clone();
                    _ = view.update(cx, |view, cx| view.pick_reaction(message_id, window, cx));
                }
            };
            let menu = menu
                .item(item("Add reaction…", IconName::Plus).on_click(pick))
                .separator()
                .item(item("Reply", IconName::Reply).on_click(on(RoomView::reply_to)))
                .item(item("Forward", IconName::Forward).on_click(forward))
                .item(item("Copy text", IconName::Copy).on_click(copy));
            let menu = match save {
                Some(save) => menu.item(item("Save as…", IconName::Download).on_click(save)),
                None => menu,
            };
            if !mine {
                return menu;
            }
            menu.separator()
                .item(item("Edit", IconName::Pencil).on_click(on(RoomView::edit)))
                .item(
                    item("Delete", IconName::Trash)
                        .danger()
                        .on_click(on(RoomView::confirm_delete)),
                )
        })
        .into_any_element()
}

/// What the next message sent quotes.
#[derive(Clone)]
struct Quoting {
    message: Message,
    /// The quote link put before the text (see `RoomView::quote_link`).
    link: String,
    /// Forwarded from somewhere, rather than a reply here.
    forwarded: bool,
}

/// A message on its way to another room: itself (to show), and the link
/// that quotes it there, made in its own room.
#[derive(Clone)]
pub struct Forward {
    pub message: Message,
    pub link: String,
}

/// A bubble's row that a sideways trackpad swipe moves either way, a reply
/// arrow appearing on the side it leaves; letting go far enough replies.
fn swipeable(
    row: AnyElement,
    message: &Message,
    offset: f32,
    view: WeakEntity<RoomView>,
    cx: &App,
) -> AnyElement {
    let swiped = message.clone();
    let shown = (offset.abs() / SWIPE_REPLY).clamp(0., 1.);
    div()
        .id(ElementId::Name(format!("{}-swipe", message.id).into()))
        .relative()
        .on_scroll(move |event, window, cx| {
            let took = view
                .update(cx, |view, cx| view.on_swipe(&swiped, event, window, cx))
                .unwrap_or(false);
            if took {
                cx.stop_propagation();
            }
        })
        .when(shown > 0., |wrapper| {
            wrapper.child(
                div()
                    .absolute()
                    .bottom_2()
                    .map(|arrow| {
                        if offset < 0. {
                            arrow.right_4()
                        } else {
                            arrow.left_4()
                        }
                    })
                    .opacity(shown)
                    .child(Icon::new(IconName::Reply).text_color(cx.theme().muted_foreground)),
            )
        })
        .child(div().relative().left(px(offset)).child(row))
        .into_any_element()
}

/// What a thread reply answers, as a quote of it: its author and text,
/// jumping to it when clicked. A message older than what's loaded is "a
/// message from earlier", until scrolling up brings it.
fn parent_quote(
    messages: &[Message],
    parent_id: &str,
    overrides: &Overrides,
    view: WeakEntity<RoomView>,
    cx: &App,
) -> AnyElement {
    let Some(index) = messages.iter().position(|m| m.id == parent_id) else {
        let parent = parent_id.to_owned();
        return attachments::quote_box(None, "A message from earlier".into(), cx)
            .id(ElementId::Name(format!("{parent_id}-answered").into()))
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                let parent = parent.clone();
                _ = view.update(cx, |view, cx| view.go_to_message(parent, window, cx));
            })
            .into_any_element();
    };
    let parent = &messages[index];
    let author = overrides
        .person_name(&parent.author.id)
        .unwrap_or(timeline::author_name(parent))
        .to_owned();
    attachments::quote_box(Some(author.into()), quoted_text(parent).into(), cx)
        .id(ElementId::Name(format!("{parent_id}-answered").into()))
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            _ = view.update(cx, |view, cx| view.reveal(index, cx));
        })
        .into_any_element()
}

/// One message as a chat bubble: yours on the right, others' on the left
/// beside their avatar. A group's first bubble has a tail pointing at its
/// author, and, in rooms with several people, their name. Hovering shows
/// the time beside the bubble. Reactions go on their own line under it,
/// lined up with the bubble's edge, so the avatar and tail stay at its foot.
#[allow(clippy::too_many_arguments)]
fn bubble_row(
    message: &Message,
    status: Option<AnyElement>,
    answers: Option<AnyElement>,
    reactions: Option<AnyElement>,
    quick: Option<AnyElement>,
    flash: bool,
    previous: Option<&Message>,
    next: Option<&Message>,
    mine: bool,
    names: bool,
    avatars: &Avatars,
    overrides: &Overrides,
    emoji: &CustomEmojis,
    previews: &Previews,
    attachments: &Entity<Attachments>,
    finding: Option<&fancy_regex::Regex>,
    today: Date,
    cx: &App,
) -> AnyElement {
    // Your name and picture for them, if you gave them one.
    let author = overrides
        .person_name(&message.author.id)
        .unwrap_or(timeline::author_name(message))
        .to_owned();
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let local = |m: &Message| m.sent_at.to_zoned_datetime(TimeZone::system());
    let sent = local(message);
    let new_day = previous.is_none_or(|previous| local(previous).date() != sent.date());
    let first = new_day || !previous.is_some_and(|previous| timeline::continues(previous, message));
    // The group's last bubble carries the tail and the avatar.
    let last = next.is_none_or(|next| {
        local(next).date() != sent.date() || !timeline::continues(message, next)
    });
    let separator = new_day.then(|| day_separator(timeline::day_label(sent.date(), today), cx));
    // Shown on hover only, beside the bubble at its foot. Hidden by opacity,
    // not colour: a text's colour is fixed when it's laid out, before GPUI
    // knows what the mouse is over; opacity is applied as it's drawn.
    // A message of yours on its way says so there instead, always.
    let time = match status {
        Some(status) => div().flex_none().pb_1().text_xs().child(status),
        None => div()
            .flex_none()
            .pb_1()
            .text_xs()
            .text_color(muted)
            .opacity(0.)
            .group_hover("message", |time| time.opacity(1.))
            .child(sent.strftime("%H:%M").to_string()),
    };
    // Holding ⌥ Option: the reaction bar, past the time, over the empty side
    // of the row (never moving anything), on the message under the mouse.
    let time = div()
        .relative()
        .flex_none()
        .child(time)
        .children(quick.map(|bar| {
            div()
                .absolute()
                .bottom_0()
                .when(mine, |at| at.right(relative(1.)).pr_2())
                .when(!mine, |at| at.left(relative(1.)).pl_2())
                .invisible()
                .group_hover("message", |bar| bar.visible())
                .child(bar)
        }));

    let content = match timeline::body(message) {
        // Something that happened: a small pill in the middle.
        Body::Event(text) => {
            let pill = div()
                .group("message")
                .flex()
                .justify_center()
                .px_4()
                .py_1()
                .child(
                    div()
                        .px_3()
                        .py(px(2.))
                        .rounded_full()
                        .bg(theme::bubble_theirs(cx))
                        .text_xs()
                        .text_color(muted)
                        .child(text),
                );
            return div().children(separator).child(pill).into_any_element();
        }
        Body::Removed => div()
            .italic()
            .text_color(muted)
            .child("Message removed")
            .into_any_element(),
        // Formatted, as the server parsed it.
        Body::Text { edited, .. } if let Some(blocks) = message.markup() => {
            let text = if mine {
                theme::bubble_mine_text(cx)
            } else {
                cx.theme().foreground
            };
            formatting::render(
                &message.id,
                &blocks,
                edited,
                formatting::Look::new(text, mine, emoji, cx).finding(finding),
                cx,
            )
        }
        // Plain text, the find bar's matches marked; "(edited)" follows it,
        // in grey, wrapping along with it.
        Body::Text { text, edited } => {
            let look = formatting::Look::new(cx.theme().foreground, mine, emoji, cx);
            let marks = finding
                .map(|pattern| find::matches(pattern, text))
                .unwrap_or_default();
            let mut highlights = find::mark(Vec::new(), &marks, look.found);
            let mut all = text.to_owned();
            if edited {
                all.push_str(" (edited)");
                highlights.push((
                    text.len() + 1..all.len(),
                    HighlightStyle {
                        color: Some(muted),
                        ..Default::default()
                    },
                ));
            }
            StyledText::new(all)
                .with_highlights(highlights)
                .into_any_element()
        }
    };

    let color = if mine {
        theme::bubble_mine(cx)
    } else {
        theme::bubble_theirs(cx)
    };
    let attachments::Rendered {
        quotes,
        files,
        unknown,
    } = attachments::render(message, attachments, cx);
    // Only attachments: no empty line of text with them.
    let alone = message.shown_text().is_empty() && !(quotes.is_empty() && files.is_empty());
    let content = (!alone).then_some(content);
    // Previews of its links, those the server found something for.
    let look = formatting::Look::new(
        if mine {
            theme::bubble_mine_text(cx)
        } else {
            cx.theme().foreground
        },
        mine,
        emoji,
        cx,
    );
    let cards: Vec<AnyElement> = message
        .link_previews()
        .iter()
        .filter(|preview| preview.has_preview())
        .enumerate()
        .map(|(index, preview)| {
            let thumbnail = preview
                .image
                .as_deref()
                .and_then(|url| previews.thumbnail(url));
            formatting::preview_card(
                format!("{}-preview{index}", message.id),
                preview,
                thumbnail,
                &look,
                cx,
            )
        })
        .collect();
    let bubble = div()
        .relative()
        // Long messages wrap at a readable line length...
        .max_w(BUBBLE_MAX_WIDTH)
        .min_w_0()
        .px_4()
        .py_2()
        .rounded(BUBBLE_RADIUS)
        .bg(color)
        .flex()
        .flex_col()
        .when(mine, |bubble| {
            bubble.text_color(theme::bubble_mine_text(cx))
        })
        // The tail takes the place of the corner it starts from.
        .when(last && !mine, |bubble| {
            bubble.rounded_bl(px(0.)).child(tail(color, Side::Left))
        })
        .when(last && mine, |bubble| {
            bubble.rounded_br(px(0.)).child(tail(color, Side::Right))
        })
        .when(first && names && !mine, |bubble| {
            bubble.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.primary)
                    .child(author.clone()),
            )
        })
        // What a thread reply answers, then any messages it quotes.
        .children(answers)
        .children(quotes)
        .children(content)
        // Narrower than the bubble: against your side, where the tail is.
        .children(cards.into_iter().map(|card| to_my_side(card, mine)))
        .children(files.into_iter().map(|file| to_my_side(file, mine)))
        // Any the library couldn't make sense of.
        .when(unknown > 0, |bubble| {
            let label = match unknown {
                1 => "1 attachment".to_owned(),
                n => format!("{n} attachments"),
            };
            bubble.child(marker(IconName::Paperclip, label, muted))
        })
        // Just jumped to: outlined for a moment.
        .when(flash, |bubble| {
            bubble.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(BUBBLE_RADIUS)
                    .border_2()
                    .border_color(theme.primary),
            )
        });

    // ...or at three quarters of the room, when that's narrower.
    let bubble = div().flex().max_w(relative(0.75)).min_w_0().child(bubble);

    let row = div()
        .group("message")
        .flex()
        // Avatar, bubble and time sit along the bottom, by the tail.
        .items_end()
        .gap_2()
        .px_4()
        .pb(px(2.))
        .pt(if first { px(10.) } else { px(2.) })
        .line_height(relative(LINE_HEIGHT))
        .map(|row| {
            if mine {
                row.justify_end().child(time).child(bubble)
            } else {
                // A column for avatars, so a group's bubbles line up; the
                // extra gap leaves room for the tail.
                let gutter = if last {
                    avatar(
                        message,
                        &author,
                        overrides
                            .person_picture(&message.author.id)
                            .or_else(|| avatars.image(&message.author.username)),
                    )
                } else {
                    div().w(AVATAR_SIZE).flex_none().into_any_element()
                };
                row.child(div().flex_none().pr(TAIL_WIDTH).child(gutter))
                    .child(bubble)
                    .child(time)
            }
        });
    // Under the bubble, from its edge: past the avatar's column (and the
    // tail's room) for others', against the right for yours.
    let reactions = reactions.map(|chips| {
        div()
            .flex()
            .px_4()
            .pt(px(2.))
            .pb(px(8.))
            .when(mine, |line| line.justify_end())
            .when(!mine, |line| {
                line.pl(px(16.) + AVATAR_SIZE + TAIL_WIDTH + px(8.))
            })
            // As wide as a bubble can be: the narrower of its widest and
            // three quarters of the room.
            .child(
                div()
                    .flex()
                    .max_w(relative(0.75))
                    .min_w_0()
                    .child(div().max_w(BUBBLE_MAX_WIDTH).min_w_0().child(chips)),
            )
    });
    div()
        .children(separator)
        .child(row)
        .children(reactions)
        .into_any_element()
}

/// Your message as it'll look, before the server has it: by you, now, under
/// the ID it'll be sent with. Its formatting comes with the server's copy;
/// a quote is made here from the message quoted.
fn draft_message(
    id: String,
    room_id: &str,
    my_id: &str,
    my_username: &str,
    text: &str,
    quoting: Option<&Quoting>,
) -> Message {
    let quote = quoting.map(|quoting| {
        json!({
            "author_name": timeline::author_name(&quoting.message),
            "text": quoting.message.text,
            "message_link": quoting.link,
        })
    });
    let draft = json!({
        "_id": id,
        "rid": room_id,
        "msg": text,
        "ts": Timestamp::now().to_string(),
        "u": { "_id": my_id, "username": my_username },
        "attachments": quote.into_iter().collect::<Vec<_>>(),
    });
    // Always reads: the test below checks it.
    serde_json::from_value(draft).expect("a draft message reads as one")
}

/// Beside a message of yours on its way: "Sending…" once it's taken a
/// while, or "Not sent" with Retry and Delete.
fn out_status(
    status: OutStatus,
    id: &str,
    this: WeakEntity<RoomView>,
    cx: &App,
) -> Option<AnyElement> {
    let theme = cx.theme();
    match status {
        OutStatus::Quiet => None,
        OutStatus::Sending => Some(
            div()
                .text_color(theme.muted_foreground)
                .child("Sending…")
                .into_any_element(),
        ),
        OutStatus::Failed => {
            let action =
                |label: &'static str, on: fn(&mut RoomView, &str, &mut Context<RoomView>)| {
                    let this = this.clone();
                    let id = id.to_owned();
                    div()
                        .id(SharedString::from(format!("{label}-{id}")))
                        .cursor_pointer()
                        .text_color(theme.primary)
                        .hover(|link| link.underline())
                        .child(label)
                        .on_click(move |_, _, cx| {
                            _ = this.update(cx, |this, cx| on(this, &id, cx));
                        })
                };
            Some(
                div()
                    .flex()
                    .gap_2()
                    .child(div().text_color(theme.danger).child("Not sent"))
                    .child(action("Retry", |this, id, cx| this.retry_outgoing(id, cx)))
                    .child(action("Delete", |this, id, cx| {
                        this.discard_outgoing(id, cx)
                    }))
                    .into_any_element(),
            )
        }
    }
}

/// Which side of a bubble its tail sticks out of.
#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
}

/// A bubble's tail: at its bottom corner, flush with its bottom edge, its tip
/// curling out to the side (the top edge a curve, hollowed in). Drawn as a
/// shape, as nothing else makes one.
fn tail(color: Hsla, side: Side) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (left, right) = (bounds.left(), bounds.right());
            let (top, bottom) = (bounds.top(), bounds.bottom());
            let mut path = PathBuilder::fill();
            let (width, height) = (right - left, bottom - top);
            // The curve bends near the bubble's side, then sweeps out to the tip.
            let bend_y = top + height * 0.9;
            match side {
                // From the bubble's side at the top, curving down to the tip
                // at the far bottom left, back along the bottom.
                Side::Left => {
                    path.move_to(point(right, top));
                    path.curve_to(point(left, bottom), point(left + width * 0.95, bend_y));
                    path.line_to(point(right, bottom));
                }
                Side::Right => {
                    path.move_to(point(left, top));
                    path.curve_to(point(right, bottom), point(right - width * 0.95, bend_y));
                    path.line_to(point(left, bottom));
                }
            }
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .bottom_0()
    .w(TAIL_WIDTH)
    .h(TAIL_HEIGHT)
    .map(|tail| match side {
        Side::Left => tail.left(-TAIL_WIDTH),
        Side::Right => tail.right(-TAIL_WIDTH),
    })
}

/// A line across the timeline with the day in the middle.
fn day_separator(label: String, cx: &App) -> impl IntoElement {
    let line = || div().flex_1().h(px(1.)).bg(cx.theme().border);
    div()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .pt_4()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().muted_foreground)
        .child(line())
        .child(label)
        .child(line())
}

/// The author's picture, or until there is one, their initials on a colour
/// of their own.
fn avatar(message: &Message, name: &str, image: Option<Arc<Image>>) -> AnyElement {
    picture(&message.author.username, name, image, AVATAR_SIZE)
}

/// A round picture `size` wide; without one, `name`'s initials on a colour
/// from `seed`, so the same person (or room) always gets the same colour.
fn picture(seed: &str, name: &str, image: Option<Arc<Image>>, size: Pixels) -> AnyElement {
    if let Some(image) = image {
        return img(image)
            .size(size)
            .flex_none()
            .rounded_full()
            .into_any_element();
    }
    let hue = seed.bytes().fold(0u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(byte as u32)
    }) % 360;
    div()
        .size(size)
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(hsla(hue as f32 / 360., 0.45, 0.42, 1.))
        .text_color(white())
        .text_size(size * 0.4)
        .font_weight(FontWeight::SEMIBOLD)
        .child(timeline::initials(name))
        .into_any_element()
}

/// A small grey line under a message, for what we don't show yet.
fn marker(icon: IconName, label: String, color: Hsla) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(color)
        .child(Icon::new(icon).size_3())
        .child(label)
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

/// What the room's dialog shows: who or what it's about, and your own name
/// and picture for them.
struct RoomForm<'a> {
    subject: &'a Subject,
    /// The name the server gives, shown when you haven't given one.
    server_name: &'a str,
    input: &'a Entity<InputState>,
    overrides: &'a Overrides,
    avatars: &'a Avatars,
    picture_error: Option<String>,
    view: WeakEntity<RoomView>,
    edits: Entity<Overrides>,
}

impl RoomForm<'_> {
    fn render(self, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (seed, server_picture, about, whose) = match self.subject {
            Subject::Person { username, .. } => (
                username.clone(),
                self.avatars.image(username),
                format!("@{username}"),
                "them",
            ),
            Subject::Room { id, .. } => (id.clone(), None, "Group chat".to_owned(), "it"),
        };
        let yours = self.overrides.name(self.subject).map(str::to_owned);
        let shown = yours.clone().unwrap_or_else(|| self.server_name.to_owned());
        let own_picture = self.overrides.picture(self.subject);
        let has_own_picture = own_picture.is_some();

        let who = div()
            .flex()
            .items_center()
            .gap_3()
            .child(picture(
                &seed,
                &shown,
                own_picture.or(server_picture),
                px(56.),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(shown),
                    )
                    .child(div().text_sm().text_color(muted).child(about)),
            );

        let input = self.input.clone();
        let edits = self.edits.clone();
        let subject = self.subject.clone();
        let name = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(Label::new(format!("Your name for {whose}")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(self.input)))
                    .child(
                        Button::new("reset-name")
                            .ghost()
                            .small()
                            .label("Reset")
                            .disabled(yours.is_none())
                            .on_click(move |_, window, cx| {
                                input.update(cx, |input, cx| input.set_value("", window, cx));
                                _ = edits.update(cx, |overrides, cx| {
                                    overrides.set_name(&subject, None, cx)
                                });
                            }),
                    ),
            );

        let view = self.view.clone();
        let subject = self.subject.clone();
        let choose = Button::new("choose-picture")
            .outline()
            .small()
            .label("Choose…")
            .on_click(move |_, window, cx| {
                let subject = subject.clone();
                _ = view.update(cx, |view, cx| view.choose_picture(subject, window, cx));
            });
        let view = self.view.clone();
        let edits = self.edits.clone();
        let subject = self.subject.clone();
        let remove = Button::new("remove-picture")
            .ghost()
            .small()
            .label("Remove")
            .disabled(!has_own_picture)
            .on_click(move |_, _, cx| {
                let removed =
                    edits.update(cx, |overrides, cx| overrides.remove_picture(&subject, cx));
                _ = view.update(cx, |view, cx| {
                    view.picture_error = removed
                        .err()
                        .map(|why| format!("Couldn't remove it: {why}"));
                    cx.notify();
                });
            });
        let pictures = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(Label::new(format!("Your picture for {whose}")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(choose)
                    .child(remove),
            );

        div()
            .flex()
            .flex_col()
            .gap_4()
            .pb_2()
            .child(who)
            .child(name)
            .child(div().flex().flex_col().child(pictures).when_some(
                self.picture_error,
                |section, why| {
                    section.child(div().pt_1().text_sm().text_color(theme.danger).child(why))
                },
            ))
            .child(
                div().text_xs().text_color(muted).child(
                    "On this computer only: nobody else sees these, and the server isn't told.",
                ),
            )
    }
}

/// A picture or card narrower than its bubble: on the right in your own
/// bubbles (by the tail), as it is on the left in others'.
fn to_my_side(element: AnyElement, mine: bool) -> AnyElement {
    if mine {
        // Allowed to shrink to the bubble's width: a card's text then wraps
        // instead of running past the bubble's edge.
        div()
            .flex()
            .justify_end()
            .min_w_0()
            .child(div().min_w_0().max_w_full().child(element))
            .into_any_element()
    } else {
        element
    }
}

#[cfg(test)]
mod tests {
    use super::{Quoting, draft_message};
    use rocketchat_api::attachment::Attachment;
    use rocketchat_api::message::Message;
    use serde_json::json;

    #[test]
    fn draft_message_reads_with_its_quote() {
        let quoted: Message = serde_json::from_value(json!({
            "_id": "q1",
            "rid": "r1",
            "msg": "the original",
            "ts": "2026-12-11T10:00:00Z",
            "u": { "_id": "u2", "username": "ana", "name": "Ana" },
        }))
        .unwrap();
        let link = "[ ](https://chat/direct/r1?msg=q1) ".to_owned();
        let quoting = Quoting {
            message: quoted,
            link: link.clone(),
            forwarded: false,
        };
        let text = format!("{link}my answer");
        let draft = draft_message("abc".into(), "r1", "u1", "me", &text, Some(&quoting));
        assert_eq!(draft.id, "abc");
        assert_eq!(draft.author.id, "u1");
        assert_eq!(draft.shown_text(), "my answer");
        let Some(Attachment::Quote(quote)) = draft.attachments().into_iter().next() else {
            panic!("no quote");
        };
        assert_eq!(quote.text, "the original");
        assert_eq!(quote.author.as_deref(), Some("Ana"));

        let plain = draft_message("def".into(), "r1", "u1", "me", "hi", None);
        assert_eq!(plain.text, "hi");
        assert!(plain.attachments().is_empty());
    }
}
