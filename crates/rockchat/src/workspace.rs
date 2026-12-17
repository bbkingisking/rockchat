//! The signed-in part of the app: the room list on the left, the open room on the right.

use gpui_kit::assets::IconName;
use gpui_kit::base::actions::{Cancel, SelectDown, SelectUp};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use rocketchat_api::directory::DirectoryChannel;
use rocketchat_api::link::{Link as DeepLink, RoomPath};
use rocketchat_api::realtime::{Event, MAX_RETRY_DELAY};
use rocketchat_api::room::{self, RoomKind};
use rocketchat_api::user::{User, UserStatus};
use rocketchat_api::{Events, Realtime, Session};

use crate::handover::{Step, unless_given_back};

use crate::attachments::Attachments;
use crate::avatars::Avatars;
use crate::cache::{self, Cache};
use crate::emoji::CustomEmojis;
use crate::formatting::Target;
use crate::overrides::Overrides;
use crate::prefetch::Prefetch;
use crate::presence::Statuses;
use crate::previews::Previews;
use crate::room_list::{self, Filter, RoomEntry};
use crate::room_view::{
    CloseFind, EditLastMessage, Forward, JumpTarget, Move, PasteFiles, RoomView,
};
use crate::saved_session::SavedSession;
use crate::server_logo::ServerLogo;
use crate::settings::Settings;
use crate::settings_window;
use crate::state::State;
use crate::theme;
use crate::tokio_bridge;
use crate::unsent::Unsent;
use crate::updates::{self, Updater};

/// Emitted once the user has logged out; the workspace is done.
pub struct LoggedOut {
    /// Something that went wrong while logging out, worth telling the user.
    pub notice: Option<SharedString>,
}

impl EventEmitter<LoggedOut> for Workspace {}

/// Width of the room list.
const SIDEBAR_WIDTH: Pixels = px(SIDEBAR_PX);
const SIDEBAR_PX: f32 = 256.;

/// How wide your menu is: as wide as your name's row in the bar at the
/// bottom, which is the sidebar less its right border, the bar's padding
/// (12 px a side), and the settings button (24 px) with its gap (8 px).
const ME_MENU_WIDTH: Pixels = px(SIDEBAR_PX - 1. - 2. * 12. - 24. - 8.);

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
pub(crate) const ITEM_RADIUS: Pixels = px(6.);

const FIRST_RETRY_DELAY: Duration = Duration::from_secs(2);

/// The realtime connection, as far as we've got opening it.
enum Live {
    Connecting {
        _task: Task<()>,
    },
    /// Events flow in, and `reading` applies them as they come.
    Connected {
        /// Keeps the connection open; dropping the last handle closes it.
        realtime: Realtime,
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        reading: Reading,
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
    /// The connection went to the tray with the closing window (Linux).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    HandedOver,
}

/// The task applying a connection's events, and how to ask it to stop and
/// give them back (to hand the connection to the tray, which only Linux has).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct Reading {
    pub(crate) task: Task<Option<Events>>,
    give_back: async_channel::Sender<()>,
}

/// Once connected: whether the connection is up right now. The library
/// reconnects by itself; this only follows what it reports.
enum Link {
    Up,
    Reconnecting,
}

/// The workspace on screen, for clicks deep in a message (mentions) that
/// can't reach it as actions: those travel up from the focused element,
/// and the workspace isn't above it when nothing inside it has the focus.
/// The workspace, and the window it's in (for what has no window at hand,
/// like a click on a notification).
struct Current(WeakEntity<Workspace>, AnyWindowHandle);

impl Global for Current {}

/// Opens the settings window (Cmd+, anywhere, or Settings… in your menu),
/// with the server's settings while logged in.
pub fn open_settings(cx: &mut App) {
    let workspace = cx
        .try_global::<Current>()
        .map(|current| current.0.clone())
        .unwrap_or_else(WeakEntity::new_invalid);
    // A complaint about an earlier logo is old news.
    _ = workspace.update(cx, |workspace, cx| {
        workspace.logo_error = None;
        cx.notify();
    });
    settings_window::open(workspace, cx);
}

/// Joins a channel being previewed: the Join button's.
pub fn join_channel(room_id: String, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.join_channel(room_id, window, cx)
    });
}

/// Something the server's directory found for the finder.
#[derive(Clone)]
enum OnServer {
    /// A channel you're not in: opens as a preview.
    Channel(DirectoryChannel),
    /// Someone you've no DM with: starts one.
    Person(User),
}

/// How long the finder waits after a key before asking the server.
const SERVER_SEARCH_DELAY: Duration = Duration::from_millis(250);
/// The most the finder shows from the server, of channels and of people.
const SERVER_RESULTS: u32 = 8;

/// Opens what a clicked mention names: see [`Workspace::open_mention`].
/// Opens the room with this ID (from a notification), bringing its window
/// forward.
/// What the tray's watcher needs to keep going while the window is closed:
/// the session, the room list as it is, and your names for people. `None`
/// without a logged-in workspace.
#[cfg(target_os = "linux")]
pub fn for_tray(cx: &mut App) -> Option<crate::tray::Handoff> {
    let workspace = cx.try_global::<Current>()?.0.upgrade()?;
    // The connection goes along, if it's open: the window is closing.
    let live = workspace.update(cx, |workspace, _| {
        std::mem::replace(&mut workspace.live, Live::HandedOver)
    });
    let connection = match live {
        Live::Connected {
            realtime, reading, ..
        } => {
            _ = reading.give_back.try_send(());
            Some((realtime, reading.task))
        }
        _ => None,
    };
    let workspace = workspace.read(cx);
    let rooms = match &workspace.rooms {
        Rooms::Loaded(rooms) => rooms.clone(),
        _ => Vec::new(),
    };
    Some(crate::tray::Handoff {
        session: workspace.session.clone(),
        rooms,
        overrides: workspace.overrides.clone(),
        connection,
        my_status: workspace.my_status,
    })
}

/// A room to open as soon as a workspace has its rooms, instead of the one
/// open last: a notification clicked while the window was closed.
#[derive(Clone)]
pub struct RoomToOpen(pub String);

impl Global for RoomToOpen {}

pub fn open_room_by_id(room_id: SharedString, cx: &mut App) {
    let Some((workspace, window)) = cx
        .try_global::<Current>()
        .and_then(|c| Some((c.0.upgrade()?, c.1)))
    else {
        log::debug!("open room: no workspace");
        return;
    };
    _ = window.update(cx, |_, window, cx| {
        window.activate_window();
        workspace.update(cx, |workspace, cx| {
            let Rooms::Loaded(rooms) = &workspace.rooms else {
                log::debug!("open room: the room list isn't loaded yet");
                return;
            };
            match rooms.iter().find(|room| room.id() == room_id.as_ref()) {
                Some(room) => workspace.open(room.clone(), window, cx),
                None => log::debug!("open room: {room_id} isn't in the list"),
            }
        });
    });
}

/// Once the fresh room list is in: opens a room asked for before it (see
/// `Workspace::open_wanted`).
fn open_wanted(cx: &mut App) {
    let Some((workspace, window)) = cx
        .try_global::<Current>()
        .and_then(|c| Some((c.0.upgrade()?, c.1)))
    else {
        return;
    };
    _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_wanted(true, window, cx));
    });
}

/// Opens a link's room (see `links`) in the workspace, bringing its window
/// to the front. `false` if there's no workspace with its room list yet,
/// for the link to wait until there is.
pub fn open_link(link: &DeepLink, cx: &mut App) -> bool {
    let Some((workspace, window)) = cx
        .try_global::<Current>()
        .and_then(|c| Some((c.0.upgrade()?, c.1)))
    else {
        return false;
    };
    window
        .update(cx, |_, window, cx| {
            window.activate_window();
            workspace.update(cx, |workspace, cx| workspace.open_link(link, window, cx))
        })
        .unwrap_or(false)
}

/// A link's room as the room list keys it: its kind and name.
fn room_key(room: &RoomPath) -> (RoomKind, &String) {
    match room {
        RoomPath::Channel(name) => (RoomKind::Channel, name),
        RoomPath::Group(name) => (RoomKind::Group, name),
        RoomPath::Direct(name) => (RoomKind::Direct, name),
    }
}

/// Forwards a message: asks where to (the room finder), then puts it above
/// that room's composer, to send with or without words.
pub fn forward(forward: Forward, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) else {
        log::debug!("forward: no workspace");
        return;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.open_finder(Some(forward), window, cx)
    });
}

/// Goes to the message a quote links to (clicking a quote).
pub fn open_message_link(link: String, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) else {
        log::debug!("quote: no workspace");
        return;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.go_to_message_link(&link, window, cx)
    });
}

pub fn open_mention(target: Target, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) else {
        log::debug!("mention: no workspace");
        return;
    };
    workspace.update(cx, |workspace, cx| {
        workspace.open_mention(target, window, cx)
    });
}

actions!(
    workspace,
    [
        /// Opens the room finder.
        FindRoom,
        /// Opens the open room's find bar.
        FindInRoom,
        /// Takes the focus out of the composer, so keys like `/` are shortcuts.
        LeaveComposer,
        /// Puts the focus back in the composer.
        BackToComposer,
        /// Opens the settings.
        OpenSettings,
    ]
);

// Vim mode's keys, out of the composer. Laid out after Zed's vim mode:
// its lists' `j`/`k`, `gg`/`G`, Ctrl+D/U and Enter for the messages, and
// its `gt`/`gT` for tabs.
actions!(
    vim,
    [
        NextMessage,
        PreviousMessage,
        FirstMessage,
        LastMessage,
        OlderMatch,
        NewerMatch,
        HalfPageDown,
        HalfPageUp,
        ReplyToMessage,
        ForwardMessage,
        CopyMessage,
        EditMessage,
        DeleteMessage,
        OpenFromMessage,
        JumpFromMessage,
        NextRoom,
        PreviousRoom,
        NextUnreadRoom,
        NextTab,
        PreviousTab,
        ShowKeys,
    ]
);

/// Where vim mode's keys work: the workspace in vim mode, with no text
/// field focused (normal mode).
const VIM: &str = "Workspace && vim && !Input";

/// Every key of vim mode with what it does, for the `?` sheet. Keep it in
/// step with the vim part of `key_bindings`.
const VIM_KEYS: &[(&str, &str)] = &[
    ("j  k", "Next or previous message"),
    ("gg  G", "First (loaded) or last message"),
    ("Ctrl+D  Ctrl+U", "Half a page down or up"),
    ("r", "Reply to the message"),
    ("f", "Forward it"),
    ("y", "Copy its text"),
    ("e  dd", "Edit or delete it (yours)"),
    ("o", "Open its link or attachment"),
    ("Enter", "Go to the message it answers"),
    ("J  K", "Next or previous room"),
    ("gu", "Next room with something unread"),
    ("gt  gT", "Next or previous tab"),
    ("/", "Find in this room (no room open: find a room)"),
    ("n  N", "Older or newer match (Escape: done)"),
    (":", "Find a room"),
    ("i", "Back to the composer (insert mode)"),
    ("Escape", "Leave the composer (normal mode)"),
    ("?", "This list"),
];

/// The workspace's shortcuts. Each applies where its context says: in the
/// workspace, while typing in the composer, or in the room finder's palette
/// (GPUI Kit's "Command"). Bound after GPUI Kit's own, so ours win ties.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(key_bindings());
    // Handled by the app, not a view: it works in every window.
    cx.on_action(|_: &OpenSettings, cx| open_settings(cx));
}

/// Paste: Cmd+V on macOS, Ctrl+V elsewhere.
const PASTE_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-v"
} else {
    "ctrl-v"
};

/// Cmd+, on macOS, as in every Mac app; Ctrl+, elsewhere.
const SETTINGS_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-,"
} else {
    "ctrl-,"
};

/// Cmd+K on macOS, Ctrl+K elsewhere. (GPUI's `secondary-k` spelling only
/// works in keymap files, not in code: it panics here.)
const FIND_ROOM_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-k"
} else {
    "ctrl-k"
};

/// How long your @ breathes while the connection's being made, before it
/// holds still (faint) to stop redrawing the window: a quick connect is
/// over long before.
const BREATHE_FOR: Duration = Duration::from_secs(30);

/// Cmd+F on macOS, Ctrl+F elsewhere.
const FIND_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-f"
} else {
    "ctrl-f"
};

/// Apart from `bind_keys` so a test can check they all parse: a bad one
/// panics at start-up.
fn key_bindings() -> Vec<KeyBinding> {
    vec![
        // Works even while typing.
        KeyBinding::new(FIND_ROOM_KEY, FindRoom, Some("Workspace")),
        // Finding in the room, from anywhere in it; in a text field too,
        // over GPUI Kit's own Cmd+F (a code editor's search).
        KeyBinding::new(FIND_KEY, FindInRoom, Some("Workspace")),
        KeyBinding::new(FIND_KEY, FindInRoom, Some("Workspace > Input")),
        // Escape in the find bar closes it, over the field's own Escape.
        KeyBinding::new("escape", CloseFind, Some("Find > Input")),
        // Anywhere: the settings window has no workspace in it, and the
        // main window may have nothing focused.
        KeyBinding::new(SETTINGS_KEY, OpenSettings, None),
        // Like vim: shortcuts when no text field has the focus...
        KeyBinding::new("/", FindInRoom, Some("Workspace && !Input")),
        KeyBinding::new(":", FindRoom, Some("Workspace && !Input")),
        KeyBinding::new("i", BackToComposer, Some("Workspace && !Input")),
        // ...and Escape leaves the composer (once it has nothing of its own
        // to close, like a menu).
        KeyBinding::new("escape", LeaveComposer, Some("Composer")),
        // Pasting in the composer: a copied picture or files are attached;
        // text goes on to the composer's own paste.
        KeyBinding::new(PASTE_KEY, PasteFiles, Some("Composer > Input")),
        // Up in an empty composer edits your last message.
        KeyBinding::new("up", EditLastMessage, Some("Composer > Input")),
        // Up and down in the finder, for vim and emacs hands too. Set on
        // its search field, where these keys would otherwise edit the text.
        KeyBinding::new("ctrl-j", SelectDown, Some("Command > Input")),
        KeyBinding::new("ctrl-k", SelectUp, Some("Command > Input")),
        KeyBinding::new("ctrl-n", SelectDown, Some("Command > Input")),
        KeyBinding::new("ctrl-p", SelectUp, Some("Command > Input")),
        // Vim mode (see `VIM_KEYS`).
        KeyBinding::new("j", NextMessage, Some(VIM)),
        KeyBinding::new("down", NextMessage, Some(VIM)),
        KeyBinding::new("k", PreviousMessage, Some(VIM)),
        KeyBinding::new("up", PreviousMessage, Some(VIM)),
        KeyBinding::new("g g", FirstMessage, Some(VIM)),
        // The find bar's matches, while it's open.
        KeyBinding::new("n", OlderMatch, Some(VIM)),
        KeyBinding::new("N", NewerMatch, Some(VIM)),
        KeyBinding::new("escape", CloseFind, Some(VIM)),
        KeyBinding::new("G", LastMessage, Some(VIM)),
        KeyBinding::new("ctrl-d", HalfPageDown, Some(VIM)),
        KeyBinding::new("ctrl-u", HalfPageUp, Some(VIM)),
        KeyBinding::new("r", ReplyToMessage, Some(VIM)),
        KeyBinding::new("f", ForwardMessage, Some(VIM)),
        KeyBinding::new("y", CopyMessage, Some(VIM)),
        KeyBinding::new("e", EditMessage, Some(VIM)),
        KeyBinding::new("d d", DeleteMessage, Some(VIM)),
        KeyBinding::new("o", OpenFromMessage, Some(VIM)),
        KeyBinding::new("enter", JumpFromMessage, Some(VIM)),
        KeyBinding::new("J", NextRoom, Some(VIM)),
        KeyBinding::new("K", PreviousRoom, Some(VIM)),
        KeyBinding::new("g u", NextUnreadRoom, Some(VIM)),
        KeyBinding::new("g t", NextTab, Some(VIM)),
        KeyBinding::new("g T", PreviousTab, Some(VIM)),
        KeyBinding::new("?", ShowKeys, Some(VIM)),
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
    /// Since when the connection's been being made (or remade), while it
    /// is: your @ breathes for a while from then (see `me_bar`).
    trying_since: Option<Instant>,
    /// Who's online, for the DM rows.
    statuses: Statuses,
    /// Readies rooms that get messages while they aren't open.
    prefetch: Entity<Prefetch>,
    /// Your own status, once known; set from your menu.
    my_status: Option<UserStatus>,
    _set_status: Option<Task<()>>,
    /// What's kept on disk between runs; shared with the avatars and rooms.
    cache: Rc<Cache>,
    /// Holds the focus when nothing inside does, so shortcuts still reach it.
    focus_handle: FocusHandle,
    /// The room finder's search field and selection; made the first time.
    finder: Option<Entity<CommandState>>,
    /// What the finder lists for what's typed, best first.
    found: Vec<RoomEntry>,
    /// What the server's directory has for what's typed: channels you're
    /// not in, people you've no DM with. Under your own rooms.
    found_on_server: Vec<OnServer>,
    /// A message waiting for the finder to say where it goes.
    forwarding: Option<Forward>,
    /// The directory search under way (a moment after the last key).
    _server_search: Option<Task<()>>,
    /// Joining a channel, then fetching the room list again.
    _joining: Option<Task<()>>,
    _open_cache: Option<Task<()>>,
    /// The server's name as its admin set it, for the top bar.
    site_name: Option<String>,
    /// Why the last logo chosen in Settings wasn't taken, shown under it.
    logo_error: Option<String>,
    /// The server's logo, if you've given it one (`server_logo.rs`).
    server_logo: Entity<ServerLogo>,
    /// Your own names and pictures for people and group chats.
    overrides: Entity<Overrides>,
    _overrides_change: Subscription,
    /// Redraws when an update is ready (the sidebar says so).
    _updater_change: Option<Subscription>,
    /// The server's custom emoji.
    emoji: Entity<CustomEmojis>,
    /// Link previews' pictures.
    previews: Entity<Previews>,
    /// Messages you wrote that the server doesn't have yet, in every room:
    /// here, so switching rooms doesn't lose them.
    unsent: Entity<Unsent>,
    _load_site_name: Option<Task<()>>,
    _load_rooms: Option<Task<()>>,
    /// Starting a DM from a mention.
    _start_direct: Option<Task<()>>,
    /// Using an invite link, before its room opens.
    _invite: Option<Task<()>>,
    _two_factor_required: Option<Task<()>>,
    _load_presence: Option<Task<()>>,
    _log_out: Option<Task<()>>,
}

impl Workspace {
    pub fn new(
        session: Session,
        user: User,
        notice: Option<SharedString>,
        cache: Rc<Cache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.set_global(Current(cx.entity().downgrade(), window.window_handle()));
        // Back from the tray: the connection it kept meanwhile, if any.
        #[cfg(target_os = "linux")]
        let kept = crate::tray::take_connection(session.client().server(), &user.id, cx);
        #[cfg(not(target_os = "linux"))]
        let kept: Option<(Realtime, Events, Option<UserStatus>)> = None;
        // Your status as it was, so your @ doesn't go grey until it's asked.
        let my_status = kept.as_ref().and_then(|kept| kept.2);
        let live = match kept {
            Some((realtime, events, _)) => Self::take_over(realtime, events, window, cx),
            None => Live::Connecting {
                _task: Self::go_live(session.clone(), FIRST_RETRY_DELAY, window, cx),
            },
        };
        // Open already when restoring at launch. Otherwise it opens in the
        // background; until then, everything comes from the network.
        let avatars = cx.new(|_| Avatars::new(session.clone(), cache.clone()));
        let server = session.client().server().to_owned();
        let server_logo = cx.new(|cx| ServerLogo::new(&server, cx));
        let overrides = cx.new(|_| Overrides::load(&server));
        // The sidebar shows your names: redraw when they change.
        let _overrides_change = cx.observe(&overrides, |_, _, cx| cx.notify());
        let _updater_change =
            Updater::get(cx).map(|updater| cx.observe(&updater, |_, _, cx| cx.notify()));
        let emoji = cx.new(|_| CustomEmojis::new(session.clone(), cache.clone()));
        let previews = cx.new(|_| Previews::new(cache.clone()));
        let unsent = cx.new(|_| Unsent::new(session.clone()));
        let attachments = cx.new(|_| Attachments::new(session.clone(), cache.clone()));
        let prefetch = cx.new(|_| {
            Prefetch::new(
                session.clone(),
                cache.clone(),
                avatars.clone(),
                attachments.clone(),
                emoji.clone(),
            )
        });
        let mut this = Self {
            session,
            user,
            rooms: Rooms::Loading,
            // The tab it was left on.
            filter: State::get(cx).sidebar_tab,
            live,
            avatars,
            attachments,
            open: None,
            notice,
            logging_out: false,
            trying_since: None,
            statuses: Statuses::default(),
            prefetch,
            my_status,
            _set_status: None,
            cache,
            focus_handle: cx.focus_handle(),
            finder: None,
            found: Vec::new(),
            found_on_server: Vec::new(),
            forwarding: None,
            _server_search: None,
            _joining: None,
            _open_cache: None,
            site_name: None,
            logo_error: None,
            server_logo,
            overrides,
            _overrides_change,
            _updater_change,
            emoji,
            previews,
            unsent,
            _load_site_name: None,
            _load_rooms: None,
            _start_direct: None,
            _invite: None,
            _two_factor_required: None,
            _load_presence: None,
            _log_out: None,
        };
        this.load_rooms(cx);
        if this.cache.is_open() {
            // Before the first frame, so "Loading rooms…" never shows; but
            // once this view exists, as opening the last room needs it.
            log::debug!("workspace: the cache came open, using it before the first frame");
            cx.defer_in(window, |this, window, cx| this.use_cache(window, cx));
        } else {
            this._open_cache = Some(this.open_cache(window, cx));
        }
        this.load_site_name(cx);
        this.emoji.update(cx, |emoji, cx| emoji.load(cx));
        // Ready before the first room with code is drawn, if code is
        // coloured. (Turned on later, the first block loads them.)
        if Settings::get(cx).code_colors {
            cx.background_spawn(async { crate::code_highlight::warm_up() })
                .detach();
        }
        // The focus may still be on the login form's fields, gone from the
        // screen: keys would then start outside the workspace and miss its
        // shortcuts (`:`, Cmd+K) until a room opened. It starts here.
        log::debug!("workspace: taking the focus");
        this.focus_handle.focus(window, cx);
        this
    }

    /// The server's name, which anyone may read. Kept in the cache, so the
    /// top bar has it at once next time.
    fn load_site_name(&mut self, cx: &mut Context<Self>) {
        let client = self.session.client().clone();
        self._load_site_name = Some(cx.spawn(async move |this, cx| {
            let result =
                tokio_bridge::run(async move { client.public_settings(&["Site_Name"]).await })
                    .await;
            let name = match result {
                Ok(settings) => settings
                    .into_iter()
                    .find_map(|setting| setting.value.as_str().map(str::to_owned)),
                Err(error) => {
                    log::warn!("couldn't fetch the server's name: {error}");
                    return;
                }
            };
            log::debug!("the server's name: {name:?}");
            _ = this.update(cx, |this, cx| {
                if let Some(name) = name {
                    this.cache.save_site_name(&name);
                    this.site_name = Some(name);
                    cx.notify();
                }
            });
        }));
    }

    /// Opens the cache off the main thread (it's on the disk),
    /// then uses it ([`Self::use_cache`]).
    fn open_cache(&self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let server = self.session.client().server().to_owned();
        let user_id = self.user.id.clone();
        let token = self.session.credentials().auth_token.clone();
        cx.spawn_in(window, async move |this, cx| {
            let opened = cx
                .background_spawn(async move { cache::open(&server, &user_id, &token) })
                .await;
            _ = this.update_in(cx, |this, window, cx| match opened {
                Ok(opened) => {
                    this.cache.set(opened);
                    this.use_cache(window, cx);
                }
                Err(error) => log::warn!("no cache this time: {error}"),
            });
        })
    }

    /// Now that the cache is open: what's stored, until the fresh copies come.
    fn use_cache(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.emoji.update(cx, |emoji, cx| emoji.use_stored(cx));
        // Fetched already: keep it for next time. If not, the stored one
        // until it comes.
        match &self.site_name {
            Some(name) => self.cache.save_site_name(name),
            None => {
                self.site_name = self.cache.site_name();
                cx.notify();
            }
        }
        // The fresh list came first (a first login, say): the rooms with
        // news couldn't be readied then, with nowhere to keep them.
        let fresh = matches!(self.rooms, Rooms::Loaded(_));
        // Also over a failed fetch (e.g. offline): stale beats nothing.
        if let Rooms::Loading | Rooms::Failed(_) = self.rooms
            && let Some(rooms) = self.cache.room_list()
        {
            log::debug!(
                "showing {} rooms from the cache until the fresh list",
                rooms.len()
            );
            self.rooms = Rooms::Loaded(rooms);
            self.update_badge(cx);
            cx.notify();
        }
        self.reopen_last_room(fresh, window, cx);
        // After reopening, so the open room isn't fetched twice.
        if fresh {
            self.prefetch_news(cx);
        }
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
            if let Some(proxy) = rocketchat_api::realtime::proxy_for(session.client().server()) {
                log::debug!("realtime: through the proxy at {proxy}");
            }
            let result = tokio_bridge::run(async move {
                let (realtime, events) = Realtime::connect(&attempt).await?;
                realtime.subscribe_room_list().await?;
                // Without it the app still works, just with no green @s.
                if let Err(error) = realtime.subscribe_presence().await {
                    log::warn!("couldn't follow who's online: {error}");
                }
                // Likewise: without it, just no desktop notifications.
                if let Err(error) = realtime.subscribe_notifications().await {
                    log::warn!("couldn't follow notifications: {error}");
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
                            reading: Self::read_events(events, window, cx),
                            link: Link::Up,
                        };
                        // After subscribing, so no change falls in between.
                        this.load_presence(cx);
                    }
                    Err(error) if error.is_logged_out() => return this.session_ended(cx),
                    Err(error) => {
                        log::warn!(
                            "realtime: couldn't connect ({error}); trying again in {retry_delay:?}"
                        );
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

    /// Starts out connected, on a connection already open (the tray's, kept
    /// while the window was closed). It follows the room list and
    /// notifications already; presence is added here.
    fn take_over(
        realtime: Realtime,
        events: Events,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Live {
        log::debug!("workspace: taking over the tray's connection");
        let subscribing = realtime.clone();
        cx.spawn_in(window, async move |this, cx| {
            let subscribed =
                tokio_bridge::run(async move { subscribing.subscribe_presence().await }).await;
            if let Err(error) = subscribed {
                log::warn!("couldn't follow who's online: {error}");
            }
            _ = this.update(cx, |this, cx| this.load_presence(cx));
        })
        .detach();
        Live::Connected {
            realtime,
            reading: Self::read_events(events, window, cx),
            link: Link::Up,
        }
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
    /// connection closes, or until asked to give the events back (or the
    /// workspace goes away): then the task returns them.
    fn read_events(mut events: Events, window: &mut Window, cx: &mut Context<Self>) -> Reading {
        let (give_back, given_back) = async_channel::bounded(1);
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                // No tokio bridge needed: the library promises `next` works
                // from any executor.
                let event = match unless_given_back(events.next(), &given_back).await {
                    Step::GiveBack => return Some(events),
                    Step::Done(Some(event)) => event,
                    Step::Done(None) => return None,
                };
                if this
                    .update_in(cx, |this, window, cx| this.on_event(event, window, cx))
                    .is_err()
                {
                    return Some(events);
                }
            }
        });
        Reading { task, give_back }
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
                if presence.user_id == self.user.id {
                    log::debug!("your status changed: {:?}", presence.status);
                    self.my_status = Some(presence.status);
                    self.show_presence_in_header(cx);
                    cx.notify();
                    return;
                }
                // Many a minute on a big server; redraw only when someone's
                // status changed.
                if self.statuses.apply(presence) {
                    self.show_presence_in_header(cx);
                    cx.notify();
                }
                return;
            }
            Event::Notification(notification) => {
                // Not for the room you're looking at.
                let looking = window.is_window_active()
                    && self.open_id(cx).as_deref() == Some(notification.room_id.as_str());
                if looking {
                    log::debug!("notification: skipped, its room is open in front");
                } else {
                    let overrides = self.overrides.read(cx);
                    let name = notification
                        .sender_id
                        .as_deref()
                        .and_then(|id| overrides.person_name(id));
                    crate::notifications::show(&notification, name, cx);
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
            Event::RoomChanged(room) => {
                // A new message in a room that isn't open: fetch it now, so
                // the room opens with it. (The open room gets it live.)
                let open = self
                    .open
                    .as_ref()
                    .map(|view| view.read(cx).room_id().to_owned());
                let newer = entries
                    .iter()
                    .find(|entry| entry.id() == room.id)
                    .filter(|entry| {
                        room.last_message_at > entry.last_message_at
                            && open.as_deref() != Some(room.id.as_str())
                    });
                if let Some(entry) = newer {
                    let kind = entry.subscription.kind;
                    self.prefetch
                        .update(cx, |prefetch, cx| prefetch.want(&room.id, kind, cx));
                }
                room_list::apply_room(entries, &room)
            }
            Event::SubscriptionRemoved { room_id } | Event::RoomRemoved { room_id } => {
                room_list::remove(entries, &room_id)
            }
            _ => return,
        }
        self.update_badge(cx);
        cx.notify();
    }

    /// The Dock icon's badge: how many rooms have something unread.
    fn update_badge(&self, cx: &App) {
        if let Rooms::Loaded(rooms) = &self.rooms {
            crate::dock::set_unread(rooms.iter().filter(|room| room.has_news()).count(), cx);
        }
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
            // Everyone's, and your own (the list leaves you out when you're
            // invisible).
            let (everyone, mine) =
                tokio_bridge::run(
                    async move { tokio::join!(session.presence(), session.my_status()) },
                )
                .await;
            _ = this.update(cx, |this, cx| {
                match everyone {
                    Ok(everyone) => {
                        log::debug!("presence from the server: {} people around", everyone.len());
                        this.statuses.replace(everyone);
                        this.show_presence_in_header(cx);
                    }
                    Err(error) => log::warn!("couldn't fetch who's online: {error}"),
                }
                match mine {
                    Ok(status) => {
                        log::debug!("your status from the server: {status:?}");
                        this.my_status = Some(status);
                        this.show_presence_in_header(cx);
                    }
                    // Known not to be known, so your @ stops breathing.
                    Err(error) => {
                        log::warn!("couldn't fetch your status: {error}");
                        this.my_status.get_or_insert(UserStatus::Unknown);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Opens the My account window, for this session.
    pub fn open_account(&mut self, cx: &mut Context<Self>) {
        crate::account_window::open(
            self.session.clone(),
            self.cache.clone(),
            cx.entity().downgrade(),
            false,
            cx,
        );
    }

    /// Right after logging in: if one of your roles requires 2FA and you
    /// have none on, says so once, by opening My account at Security. Only
    /// that: the server itself doesn't enforce it, and rockchat leaves the
    /// choice to you, with no reminders afterwards.
    pub fn check_two_factor_required(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        self._two_factor_required = Some(cx.spawn(async move |this, cx| {
            let asked = session.clone();
            let found = tokio_bridge::run(async move {
                let options = asked.client().account_options().await?;
                if !options.two_factor_app && !options.two_factor_email {
                    return Ok(None);
                }
                let profile = asked.profile().await?;
                let roles = asked.roles().await?;
                Ok::<_, rocketchat_api::Error>(Some((options, profile, roles)))
            })
            .await;
            let (options, profile, roles) = match found {
                Ok(Some(found)) => found,
                Ok(None) => return,
                Err(error) => {
                    log::debug!("2FA required? couldn't tell: {error}");
                    return;
                }
            };
            let requiring: Vec<_> = roles
                .iter()
                .filter(|role| role.requires_two_factor && profile.roles.contains(&role.id))
                .map(|role| role.name.as_str())
                .collect();
            let has = (options.two_factor_app && profile.two_factor_app)
                || (options.two_factor_email && profile.two_factor_email);
            log::debug!("2FA required by your roles: {requiring:?}; you have it on: {has}");
            if requiring.is_empty() || has {
                return;
            }
            _ = this.update(cx, |this, cx| {
                crate::account_window::open(
                    session,
                    this.cache.clone(),
                    cx.entity().downgrade(),
                    true,
                    cx,
                );
                this._two_factor_required = None;
            });
        }));
    }

    /// Your name or username changed in the My account window: shown at once.
    pub fn profile_changed(
        &mut self,
        profile: &rocketchat_api::user::Profile,
        cx: &mut Context<Self>,
    ) {
        if self.user.id == profile.id {
            self.user.username = profile.username.clone();
            self.user.name = profile.name.clone();
            cx.notify();
        }
    }

    /// Your picture changed in the My account window: fetched afresh, so
    /// your messages show the new one.
    pub fn avatar_changed(&mut self, cx: &mut Context<Self>) {
        let username = self.user.username.clone();
        self.avatars
            .update(cx, |avatars, cx| avatars.refetch(&username, cx));
    }

    /// Asks before logging out: it also deletes what's cached, so coming
    /// back means loading everything again.
    fn confirm_log_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Log out?")
                .description(
                    "Your saved login and everything kept on this computer for \
                     this account are removed. Logging in again loads it all afresh.",
                )
                .show_cancel(true)
                .ok_text("Log out")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    _ = this.update(cx, |workspace, cx| workspace.log_out(cx));
                    // Closes the dialog.
                    true
                })
        });
    }

    /// Sets your status from your menu. Shown at once; put back, with a
    /// note, if the server refuses.
    fn set_status(&mut self, status: UserStatus, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.my_status.replace(status);
        self.show_presence_in_header(cx);
        cx.notify();
        let session = self.session.clone();
        self._set_status = Some(cx.spawn_in(window, async move |this, cx| {
            let result = tokio_bridge::run(async move { session.set_status(status).await }).await;
            if let Err(error) = result {
                _ = this.update_in(cx, |this, window, cx| {
                    this.my_status = before;
                    this.show_presence_in_header(cx);
                    window.push_notification(format!("Couldn't change your status: {error}"), cx);
                    cx.notify();
                });
            }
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
                        this.prefetch_news(cx);
                        this.update_badge(cx);
                        // A room asked for may only be in this list.
                        if cx.has_global::<RoomToOpen>() || cx.has_global::<crate::links::Pending>()
                        {
                            cx.defer(open_wanted);
                        }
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

    /// After the room list (re)loads: readies the rooms with news, newest
    /// first, as their messages may have come while we weren't listening.
    /// Only so many: a first login can find every room "new".
    fn prefetch_news(&mut self, cx: &mut Context<Self>) {
        const MOST: usize = 20;
        let Rooms::Loaded(rooms) = &self.rooms else {
            return;
        };
        // Still opening (after a login): it asks again once open.
        if !self.cache.is_open() {
            log::debug!("prefetch: the cache isn't open yet, the rooms with news wait");
            return;
        }
        let open = self.open_id(cx);
        let news: Vec<(String, RoomKind)> = rooms
            .iter()
            .filter(|room| room.has_news() && open.as_deref() != Some(room.id()))
            .take(MOST)
            .map(|room| (room.id().to_owned(), room.subscription.kind))
            .collect();
        log::debug!("prefetch: {} rooms with news", news.len());
        self.prefetch.update(cx, |prefetch, cx| {
            for (room_id, kind) in &news {
                prefetch.want(room_id, *kind, cx);
            }
        });
    }

    /// Opens `room` on the right, unless it's open already.
    fn open(&mut self, room: RoomEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.show_room(room, false, window, cx);
    }

    /// Opens a public channel the user isn't in, to read before joining.
    fn preview_channel(
        &mut self,
        channel: DirectoryChannel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        log::debug!("previewing #{}", channel.name);
        let entry = RoomEntry {
            subscription: room::Subscription {
                room_id: channel.id.clone(),
                kind: channel.kind,
                name: channel.name.clone(),
                fname: channel.fname.clone(),
                unread: 0,
                alert: false,
                open: true,
                favorite: false,
                last_seen: None,
            },
            last_message_at: None,
            members: Vec::new(),
        };
        self.show_room(entry, true, window, cx);
        // A preview has no composer to type in: the focus goes to the
        // workspace (vim's normal mode), or it would stay with the composer
        // of the room shown before, which is gone, and keys would go nowhere.
        self.focus_handle.focus(window, cx);
        if Settings::get(cx).vim_mode
            && let Some(view) = &self.open
        {
            view.update(cx, |view, cx| view.start_cursor(cx));
        }
    }

    fn show_room(
        &mut self,
        room: RoomEntry,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_id(cx).as_deref() == Some(room.id()) {
            return;
        }
        if !preview {
            self.cache.save_last_room(room.id());
        }
        let session = self.session.clone();
        let realtime = match &self.live {
            Live::Connected { realtime, .. } => Some(realtime.clone()),
            Live::Connecting { .. } | Live::Waiting { .. } | Live::Ended | Live::HandedOver => None,
        };
        // It keeps its own copy up to date now: prefetch leaves it alone.
        let opened = room.id().to_owned();
        self.prefetch
            .update(cx, |prefetch, _| prefetch.opened(&opened));
        // Replacing the old view drops it, which cancels anything it was
        // loading and stops following its room.
        self.open = Some(cx.new(|cx| {
            let view = RoomView::new(
                session,
                realtime,
                self.cache.clone(),
                self.avatars.clone(),
                self.attachments.clone(),
                self.overrides.clone(),
                self.emoji.clone(),
                self.previews.clone(),
                self.unsent.clone(),
                self.user.id.clone(),
                self.user.username.clone(),
                room,
                window,
                cx,
            );
            if preview { view.previewing() } else { view }
        }));
        self.show_presence_in_header(cx);
        cx.notify();
    }

    /// Opens a link's room, or says why not. `false` while the room list
    /// isn't there yet.
    fn open_link(&mut self, link: &DeepLink, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Rooms::Loaded(rooms) = &self.rooms else {
            return false;
        };
        let Some(server) = link.server() else {
            return true;
        };
        let here = self.session.client().server();
        let here_host = here.split_once("://").map_or(here, |(_, rest)| rest);
        if !server.is(here) {
            log::debug!("links: for {}, not {here}", server.host);
            window.push_notification(
                format!(
                    "That link is for {}, and rockchat is logged in to {here_host}.",
                    server.host
                ),
                cx,
            );
            return true;
        }
        let room = match link {
            DeepLink::Room { room, .. } => room,
            DeepLink::Invite { token, .. } => {
                self.use_invite(token.clone(), window, cx);
                return true;
            }
            _ => return true,
        };
        let (kind, name) = room_key(room);
        let found = rooms.iter().find(|entry| {
            entry.subscription.kind == kind
                && (entry.subscription.name == *name || entry.id() == name)
        });
        match found {
            Some(entry) => {
                log::debug!("links: opening {}", entry.subscription.name);
                self.open(entry.clone(), window, cx);
            }
            // Not in the list: not a member (the server only shows private
            // groups to their members, so they may not exist either), or
            // no DM with them yet.
            None => {
                log::debug!("links: {name} isn't in the room list");
                let text = match room {
                    RoomPath::Channel(_) => {
                        format!("You're not in #{name} on {here_host}, or it doesn't exist.")
                    }
                    RoomPath::Group(_) => {
                        format!("You're not in {name} on {here_host}, or it doesn't exist.")
                    }
                    RoomPath::Direct(_) => {
                        format!("You have no direct messages with @{name} on {here_host} yet.")
                    }
                };
                window.push_notification(text, cx);
            }
        }
        true
    }

    /// Opens the room that was open last time, if it's still in the list
    /// and nothing's open yet; but first a room asked for before there was
    /// a list (see [`Self::open_wanted`]). `fresh`: the list is the
    /// server's, not the cache's.
    fn reopen_last_room(&mut self, fresh: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_wanted(fresh, window, cx) || self.open.is_some() {
            return;
        }
        let Some(room_id) = self.cache.last_room() else {
            return;
        };
        let Rooms::Loaded(rooms) = &self.rooms else {
            return;
        };
        match rooms.iter().find(|room| room.id() == room_id) {
            Some(room) => {
                log::debug!("reopening the last room, {}", room.subscription.name);
                self.open(room.clone(), window, cx);
            }
            None => log::debug!("the last room isn't in the list any more"),
        }
    }

    /// Opens a room asked for before the list was there: a clicked
    /// notification's ([`RoomToOpen`], when the window was in the tray) or a
    /// link's (`links::Pending`). A room missing from the cache's list may
    /// be new (a first DM, say), so the ask waits for the server's list
    /// (`fresh`) before it's given up on. Whether it opened one.
    fn open_wanted(&mut self, fresh: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Rooms::Loaded(rooms) = &self.rooms else {
            return false;
        };
        if let Some(crate::links::Pending(link)) = cx.try_global::<crate::links::Pending>().cloned()
        {
            if !fresh && self.link_waits(&link) {
                log::debug!("links: its room isn't in the cached list; waiting for the fresh one");
                return false;
            }
            cx.remove_global::<crate::links::Pending>();
            let before = self.open.as_ref().map(|open| open.entity_id());
            self.open_link(&link, window, cx);
            return self.open.as_ref().map(|open| open.entity_id()) != before;
        }
        let Some(RoomToOpen(room_id)) = cx.try_global::<RoomToOpen>().cloned() else {
            return false;
        };
        match rooms.iter().find(|room| room.id() == room_id) {
            Some(room) => {
                cx.remove_global::<RoomToOpen>();
                log::debug!("opening the room asked for, {}", room.subscription.name);
                self.open(room.clone(), window, cx);
                true
            }
            None if fresh => {
                cx.remove_global::<RoomToOpen>();
                log::debug!("the room asked for, {room_id}, isn't in the list");
                false
            }
            None => {
                log::debug!(
                    "the room asked for isn't in the cached list; waiting for the fresh one"
                );
                false
            }
        }
    }

    /// Whether a link is for a room on this server that the list doesn't
    /// have (yet).
    fn link_waits(&self, link: &DeepLink) -> bool {
        let (DeepLink::Room { server, room }, Rooms::Loaded(rooms)) = (link, &self.rooms) else {
            return false;
        };
        if !server.is(self.session.client().server()) {
            return false;
        }
        let (kind, name) = room_key(room);
        !rooms.iter().any(|entry| {
            entry.subscription.kind == kind
                && (entry.subscription.name == *name || entry.id() == name)
        })
    }

    pub(crate) fn server_logo(&self) -> &Entity<ServerLogo> {
        &self.server_logo
    }

    /// The server logo's loop length, if there's a logo.
    pub(crate) fn logo_length(&self, cx: &App) -> Option<f32> {
        self.server_logo.read(cx).length()
    }

    /// Why the last logo file chosen wasn't taken.
    pub(crate) fn logo_error(&self) -> Option<String> {
        self.logo_error.clone()
    }

    /// Settings → Server → Server logo → Choose…: a file picker, then the
    /// file is checked and copied (`ServerLogo::install`); if it isn't a
    /// logo, a notification says why.
    pub(crate) fn choose_server_logo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use as logo".into()),
        });
        let logo = self.server_logo.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let Ok(installing) =
                cx.update(|_, cx| logo.update(cx, |logo, cx| logo.install(path, cx)))
            else {
                return;
            };
            let result = installing.await;
            _ = this.update(cx, |this, cx| {
                this.logo_error = result.err();
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn remove_server_logo(&mut self, cx: &mut Context<Self>) {
        self.logo_error = self
            .server_logo
            .update(cx, |logo, cx| logo.remove(cx))
            .err()
            .map(|why| format!("Couldn't remove it: {why}"));
        cx.notify();
    }

    /// Opens the room finder: GPUI Kit's command palette in a dialog,
    /// A mention in a message was clicked: a person opens your DM with them
    /// (started if there isn't one yet; yourself, your note to self), a
    /// channel or group opens if you're in it.
    fn open_mention(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Rooms::Loaded(rooms) = &self.rooms else {
            log::debug!("mention: the room list isn't loaded yet");
            return;
        };
        let found = match &target {
            Target::Person(username) => rooms
                .iter()
                .find(|room| {
                    room.subscription.kind == RoomKind::Direct
                        && room.subscription.name == *username
                })
                .cloned(),
            Target::Room(name) => rooms
                .iter()
                .find(|room| {
                    room.subscription.kind != RoomKind::Direct && room.subscription.name == *name
                })
                .cloned(),
            Target::Url(_) => return,
        };
        if let Some(room) = found {
            log::debug!("mention: opening {}", room.name());
            self.open(room, window, cx);
            return;
        }
        match &target {
            Target::Person(username) => self.start_direct(username.clone(), window, cx),
            Target::Room(name) => self.preview_by_name(name.clone(), window, cx),
            Target::Url(_) => {}
        }
    }

    /// Starts a DM with `username` (or finds the server's), then fetches
    /// the room list again so it's in the sidebar, and opens it.
    fn start_direct(&mut self, username: String, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("no DM with {username} yet, starting one");
        let session = self.session.clone();
        let task = self.then_open(
            async move { Ok(session.direct_room(&username).await?.id) },
            "Couldn't open the conversation",
            window,
            cx,
        );
        self._start_direct = Some(task);
    }

    /// Joins the room an invite link is for (fine if already in it), then
    /// opens it.
    fn use_invite(&mut self, token: String, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("links: using an invite");
        let session = self.session.clone();
        self._invite = Some(cx.spawn_in(window, async move |this, cx| {
            let result = tokio_bridge::run(async move { session.use_invite(&token).await }).await;
            _ = this.update_in(cx, |this, window, cx| match result {
                Ok(room) => {
                    log::debug!("links: the invite is for {}; opening it", room.name);
                    let task = this.then_open(
                        async move { Ok(room.id) },
                        "Couldn't open the room",
                        window,
                        cx,
                    );
                    this._start_direct = Some(task);
                }
                Err(rocketchat_api::Error::Api(api)) if api.code() == "error-invalid-token" => {
                    log::debug!("links: the invite is no good");
                    window.push_notification(
                        "That invite has expired or been used up; ask for a new one.",
                        cx,
                    );
                }
                Err(error) => {
                    log::warn!("links: couldn't use the invite: {error}");
                    window.push_notification(format!("Couldn't use the invite: {error}"), cx);
                }
            });
        }));
    }

    /// Joins a previewed channel; then it's a room like any other.
    fn join_channel(&mut self, room_id: String, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("joining a channel");
        let session = self.session.clone();
        let task = self.then_open(
            async move {
                session.join_channel(&room_id).await?;
                Ok(room_id)
            },
            "Couldn't join",
            window,
            cx,
        );
        self._joining = Some(task);
    }

    /// Does `work` on the server (it gives a room's ID), fetches the room
    /// list again so the room is in the sidebar, and opens it there. If it
    /// fails, a notification starting `failed` says why.
    fn then_open(
        &mut self,
        work: impl Future<Output = Result<String, rocketchat_api::Error>> + Send + 'static,
        failed: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = tokio_bridge::run(async move {
                let room_id = work.await?;
                let (subscriptions, rooms) =
                    tokio::try_join!(session.subscriptions(), session.rooms())?;
                Ok::<_, rocketchat_api::Error>((room_id, subscriptions, rooms))
            })
            .await;
            _ = this.update_in(cx, |this, window, cx| match result {
                Ok((room_id, subscriptions, rooms)) => {
                    let rooms = room_list::build(subscriptions, &rooms);
                    let entry = rooms.iter().find(|entry| entry.id() == room_id).cloned();
                    this.cache.save_room_list(&rooms);
                    this.rooms = Rooms::Loaded(rooms);
                    match entry {
                        Some(entry) => {
                            log::debug!("{} is in the room list now, opening it", entry.name());
                            // Opened afresh: a preview of it becomes the room.
                            this.open = None;
                            this.open(entry, window, cx);
                            // Ready to write (joined, or a DM started).
                            this.back_to_composer(&BackToComposer, window, cx);
                        }
                        None => log::warn!("the room isn't in the room list"),
                    }
                    cx.notify();
                }
                Err(error) => {
                    log::warn!("{failed}: {error}");
                    if let Some(view) = &this.open {
                        view.update(cx, |view, cx| view.join_failed(cx));
                    }
                    window.push_notification(format!("{failed}: {error}"), cx);
                }
            });
        })
    }

    /// listing what `room_list::find` matches. Enter opens the room, Escape
    /// clears what's typed, then closes it.
    fn find_room(&mut self, _: &FindRoom, window: &mut Window, cx: &mut Context<Self>) {
        self.open_finder(None, window, cx);
    }

    /// The room finder: to go to a room, or (with `forward`) to pick where
    /// a message goes; then only your own rooms are offered.
    fn open_finder(
        &mut self,
        forward: Option<Forward>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Rooms::Loaded(rooms) = &self.rooms else {
            return;
        };
        if window.has_active_dialog(cx) {
            return;
        }
        let forwarding = forward.is_some();
        self.forwarding = forward;
        self.found = rooms.clone();
        self.found_on_server.clear();
        self._server_search = None;
        let state = self
            .finder
            .get_or_insert_with(|| cx.new(|cx| CommandState::new(window, cx)))
            .clone();
        // Starts empty each time.
        state.update(cx, |state, cx| state.set_query("", window, cx));
        let this = cx.entity().downgrade();
        // Built again on every frame the dialog shows, from what's found now.
        window.open_dialog(cx, move |dialog, _, cx| {
            let state = state.clone();
            let this = this.clone();
            dialog
                .font(crate::fonts::ui(cx))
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
                    let workspace = workspace.read(cx);
                    let mine: Vec<CommandItem> = workspace
                        .found
                        .iter()
                        .map(|room| {
                            CommandItem::new()
                                .label(workspace.room_name(room, cx))
                                .icon(Icon::new(kind_icon(room.subscription.kind)))
                        })
                        .collect();
                    let on_server: Vec<CommandItem> = workspace
                        .found_on_server
                        .iter()
                        .map(|found| match found {
                            OnServer::Channel(channel) => {
                                let members = match channel.member_count {
                                    Some(1) => " · 1 member".to_owned(),
                                    Some(count) => format!(" · {count} members"),
                                    None => String::new(),
                                };
                                CommandItem::new()
                                    .label(format!("{}{members}", channel.display_name()))
                                    .icon(Icon::new(IconName::Hash))
                            }
                            OnServer::Person(person) => {
                                let label = match person.name.as_deref() {
                                    Some(name) if !name.is_empty() => {
                                        format!("{name} · @{}", person.username)
                                    }
                                    _ => format!("@{}", person.username),
                                };
                                CommandItem::new()
                                    .label(label)
                                    .icon(Icon::new(IconName::AtSign))
                            }
                        })
                        .collect();
                    // Which section is the server's: the palette numbers
                    // only the groups it's given.
                    let server_section = if mine.is_empty() { 0 } else { 1 };
                    let mut command = Command::new(&state);
                    if !mine.is_empty() {
                        command = command.group(CommandGroup::new().items(mine));
                    }
                    if !on_server.is_empty() {
                        command = command
                            .group(CommandGroup::new().label("On the server").items(on_server));
                    }
                    let on_query = this.clone();
                    let on_confirm = this.clone();
                    content.child(
                        command
                            .bordered(false)
                            // We match (and rank) ourselves.
                            .filterable(false)
                            .placeholder(if forwarding {
                                "Forward to…"
                            } else {
                                "Go to a room, or find one…"
                            })
                            .on_query(move |query, window, cx| {
                                _ = on_query.update(cx, |this, cx| {
                                    this.search(query, cx);
                                    if !forwarding {
                                        this.search_server(query, window, cx);
                                    }
                                    cx.notify();
                                });
                                // The dialog belongs to the window's root.
                                window.refresh();
                            })
                            .on_confirm(move |index, window, cx| {
                                window.close_dialog(cx);
                                _ = on_confirm.update(cx, |this, cx| {
                                    if index.section == server_section
                                        && !this.found_on_server.is_empty()
                                        && (server_section == 1 || this.found.is_empty())
                                    {
                                        this.go_to_server_found(index.row, window, cx);
                                    } else {
                                        this.go_to_found(index.row, window, cx);
                                        this.hand_over_forward(window, cx);
                                    }
                                });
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

    /// Goes to the message a quote's link points at: in this room, or
    /// another one you're in, opening it.
    fn go_to_message_link(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((kind, room_key, message_id)) = parse_message_link(link) else {
            log::debug!("quote: a link not understood");
            return;
        };
        let Rooms::Loaded(rooms) = &self.rooms else {
            return;
        };
        // Links name channels and groups by name, DMs by room ID (or,
        // from some clients, the other person's username).
        let room = rooms.iter().find(|room| match kind {
            "direct" => {
                room.id() == room_key
                    || (room.subscription.kind == RoomKind::Direct
                        && room.subscription.name == room_key)
            }
            _ => room.subscription.name == room_key || room.id() == room_key,
        });
        let Some(room) = room.cloned() else {
            log::debug!("quote: its room isn't one of yours");
            window.push_notification("That message is in a room you're not in.", cx);
            return;
        };
        if self.open_id(cx).as_deref() != Some(room.id()) {
            log::debug!("quote: opening its room, {}", room.subscription.name);
            if !self.filter.shows(&room) {
                self.set_filter(Filter::All, cx);
            }
            self.open(room, window, cx);
        }
        if let Some(view) = &self.open {
            view.update(cx, |view, cx| view.go_to_message(message_id, window, cx));
        }
        cx.notify();
    }

    /// After picking where a message goes: the room, now open, gets it.
    fn hand_over_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(forward) = self.forwarding.take() else {
            return;
        };
        if let Some(view) = &self.open {
            view.update(cx, |view, cx| view.forward_here(forward, window, cx));
        }
    }

    fn search(&mut self, query: &str, cx: &App) {
        if let Rooms::Loaded(rooms) = &self.rooms {
            let overrides = self.overrides.read(cx);
            let me = &self.user.id;
            self.found = room_list::find(rooms, query, |room| {
                overrides.room_name(room, me).map(str::to_owned)
            });
        }
    }

    /// A `#channel` mention of a channel you're not in: found in the
    /// directory and opened as a preview.
    fn preview_by_name(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("mention: not in #{name}, looking in the directory");
        let session = self.session.clone();
        let wanted = name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let found =
                tokio_bridge::run(
                    async move { session.find_channels(&wanted, SERVER_RESULTS).await },
                )
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                match found.map(|channels| channels.into_iter().find(|c| c.name == name)) {
                    Ok(Some(channel)) => this.preview_channel(channel, window, cx),
                    Ok(None) => {
                        log::debug!("mention: #{name} isn't in the directory");
                        window.push_notification(
                            format!("#{name} is private, or doesn't exist."),
                            cx,
                        );
                    }
                    Err(error) => {
                        log::warn!("mention: couldn't search the directory: {error}");
                        window.push_notification(format!("Couldn't look up #{name}: {error}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Asks the server's directory about what's typed in the finder, a
    /// moment after the last key; under your own rooms, what you aren't in.
    fn search_server(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.found_on_server.clear();
        let query = query.trim().to_owned();
        // A letter matches half the server.
        if query.chars().count() < 2 {
            self._server_search = None;
            return;
        }
        let session = self.session.clone();
        self._server_search = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SERVER_SEARCH_DELAY).await;
            log::debug!("finder: asking the directory");
            let text = query.clone();
            let found = tokio_bridge::run(async move {
                tokio::try_join!(
                    session.find_channels(&text, SERVER_RESULTS),
                    session.find_users(&text, SERVER_RESULTS)
                )
            })
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                let (channels, people) = match found {
                    Ok(found) => found,
                    Err(error) => {
                        log::warn!("finder: couldn't search the directory: {error}");
                        return;
                    }
                };
                let Rooms::Loaded(rooms) = &this.rooms else {
                    return;
                };
                let joined = |id: &str| rooms.iter().any(|room| room.id() == id);
                let has_dm = |username: &str| {
                    rooms.iter().any(|room| {
                        room.subscription.kind == RoomKind::Direct
                            && room.subscription.name == username
                    })
                };
                let channels = channels
                    .into_iter()
                    .filter(|channel| channel.kind == RoomKind::Channel && !joined(&channel.id))
                    .map(OnServer::Channel);
                let people = people
                    .into_iter()
                    .filter(|person| person.id != this.user.id && !has_dm(&person.username))
                    .map(OnServer::Person);
                this.found_on_server = channels.chain(people).collect();
                log::debug!(
                    "finder: {} on the server you're not in touch with",
                    this.found_on_server.len()
                );
                cx.notify();
                // The finder is in the window's root, not in us.
                window.refresh();
            });
        }));
    }

    /// Opens what the finder's "On the server" listed at `row`: a channel
    /// as a preview, a person's DM (started).
    fn go_to_server_found(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(found) = self.found_on_server.get(row).cloned() else {
            return;
        };
        match found {
            OnServer::Channel(channel) => self.preview_channel(channel, window, cx),
            OnServer::Person(person) => self.start_direct(person.username, window, cx),
        }
    }

    /// Opens what the finder listed at `row`, showing all rooms if the
    /// current tab would hide it, ready to type.
    fn go_to_found(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.found.get(row).cloned() else {
            return;
        };
        if !self.filter.shows(&room) {
            self.set_filter(Filter::All, cx);
        }
        self.open(room, window, cx);
        self.back_to_composer(&BackToComposer, window, cx);
        cx.notify();
    }

    fn leave_composer(&mut self, _: &LeaveComposer, window: &mut Window, cx: &mut Context<Self>) {
        // An edit or a reply being written goes first; the next Escape leaves.
        if let Some(view) = &self.open
            && view.update(cx, |view, cx| {
                view.cancel_edit(window, cx) || view.cancel_reply(cx)
            })
        {
            return;
        }
        self.focus_handle.focus(window, cx);
        // Vim mode's normal mode: the cursor shows, on the newest message.
        if Settings::get(cx).vim_mode
            && let Some(view) = &self.open
        {
            view.update(cx, |view, cx| view.start_cursor(cx));
        }
        cx.notify();
    }

    /// Hands a vim key for the messages to the open room.
    fn on_open_room(
        &mut self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut RoomView, &mut Context<RoomView>),
    ) {
        if let Some(view) = &self.open {
            view.update(cx, act);
        }
    }

    fn vim_move(&mut self, to: Move, cx: &mut Context<Self>) {
        self.on_open_room(cx, |view, cx| view.move_cursor(to, cx));
    }

    /// The rooms the sidebar lists, in its order: its tab's.
    fn listed_rooms(&self) -> Vec<RoomEntry> {
        let Rooms::Loaded(rooms) = &self.rooms else {
            return Vec::new();
        };
        let filter = if room_list::filters(rooms).contains(&self.filter) {
            self.filter
        } else {
            Filter::All
        };
        rooms
            .iter()
            .filter(|room| filter.shows(room))
            .cloned()
            .collect()
    }

    /// `J` and `K`: opens the room below or above the open one.
    fn step_room(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rooms = self.listed_rooms();
        let open_id = self.open_id(cx);
        let here = rooms
            .iter()
            .position(|room| open_id.as_deref() == Some(room.id()));
        let next = match (here, down) {
            (None, _) => Some(0),
            (Some(index), true) => (index + 1 < rooms.len()).then_some(index + 1),
            (Some(index), false) => index.checked_sub(1),
        };
        if let Some(room) = next.and_then(|index| rooms.get(index)) {
            log::debug!("vim: to the room {}", if down { "below" } else { "above" });
            self.open_by_keys(room.clone(), window, cx);
        }
    }

    /// Opens a room from vim mode, staying in normal mode.
    fn open_by_keys(&mut self, room: RoomEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.open(room, window, cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// `gu`: the next room below the open one with something unread, round
    /// to the top; in the tab shown, or else in all rooms.
    fn next_unread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open_id = self.open_id(cx);
        let after_open = |rooms: &[RoomEntry]| {
            let here = rooms
                .iter()
                .position(|room| open_id.as_deref() == Some(room.id()))
                .map_or(0, |index| index + 1);
            rooms[here..]
                .iter()
                .chain(&rooms[..here])
                .find(|room| room.has_news() && open_id.as_deref() != Some(room.id()))
                .cloned()
        };
        let found = after_open(&self.listed_rooms()).or_else(|| {
            let Rooms::Loaded(all) = &self.rooms else {
                return None;
            };
            let room = after_open(all)?;
            self.set_filter(Filter::All, cx);
            Some(room)
        });
        match found {
            Some(room) => {
                log::debug!("vim: to the next unread room");
                self.open_by_keys(room, window, cx);
            }
            None => window.push_notification("Nothing unread.", cx),
        }
    }

    /// `gt` and `gT`: the next or previous tab, round at the ends.
    fn step_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Rooms::Loaded(rooms) = &self.rooms else {
            return;
        };
        let filters = room_list::filters(rooms);
        let here = filters
            .iter()
            .position(|filter| *filter == self.filter)
            .unwrap_or(0);
        let count = filters.len();
        let next = if forward {
            (here + 1) % count
        } else {
            (here + count - 1) % count
        };
        self.set_filter(filters[next], cx);
        cx.notify();
    }

    /// `?`: every vim key, in a dialog.
    fn show_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.open_dialog(cx, |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            dialog
                .font(crate::fonts::ui(cx))
                .title("Vim mode")
                .w(px(420.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .pb_2()
                        .children(VIM_KEYS.iter().map(|(keys, what)| {
                            div()
                                .flex()
                                .gap_4()
                                .child(
                                    div()
                                        .w(px(120.))
                                        .flex_none()
                                        .font_family("monospace")
                                        .text_sm()
                                        .child(*keys),
                                )
                                .child(div().text_sm().text_color(muted).child(*what))
                        })),
                )
        });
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

    /// Shows the rooms of one tab, remembering it for the next launch.
    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if self.filter != filter {
            log::debug!("sidebar: the {filter:?} tab");
        }
        self.filter = filter;
        State::update(cx, |state| state.sidebar_tab = filter);
        cx.notify();
    }

    /// A room's name as shown: yours for it (or its person) if you gave one.
    fn room_name(&self, room: &RoomEntry, cx: &App) -> String {
        self.overrides
            .read(cx)
            .room_name(room, &self.user.id)
            .unwrap_or(room.name())
            .to_owned()
    }

    /// The status a room's @ shows: a DM's other person's, or yours in
    /// your note to self; `None` for rooms that aren't DMs, and DMs whose
    /// people are offline.
    fn status_of(&self, room: &RoomEntry) -> Option<UserStatus> {
        (room.subscription.kind == RoomKind::Direct)
            .then(|| {
                self.statuses.in_direct(
                    &room.subscription.name,
                    &self.user.username,
                    self.my_status,
                )
            })
            .flatten()
    }

    /// Tells the open room's header its person's status.
    fn show_presence_in_header(&self, cx: &mut Context<Self>) {
        if let Some(view) = &self.open {
            let status = self.status_of(view.read(cx).room());
            view.update(cx, |view, cx| view.set_status(status, cx));
        }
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
            .child(SidebarMenu::new().children(items));

        // The server's name on top, in a bar as tall as the open room's.
        let server = top_bar_name(self.site_name.as_deref(), self.session.client().server());
        let logo = self.server_logo.clone();
        let top_bar = div()
            .id("top-bar")
            .w(SIDEBAR_WIDTH)
            .h(TOP_BAR_HEIGHT)
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_b_1()
            .border_color(cx.theme().sidebar_border)
            .font_weight(FontWeight::SEMIBOLD)
            // The logo plays while the bar is hovered (with the pointer
            // really in the window: see `server_logo::pointer_in`).
            .on_hover(move |hovered, window, cx| {
                let hovered = *hovered && crate::server_logo::pointer_in(window);
                logo.update(cx, |logo, cx| logo.set_hovered(hovered, cx));
            })
            .when(self.server_logo.read(cx).is_shown(), |bar| {
                bar.child(self.server_logo.clone())
            })
            .child(div().flex_1().min_w_0().truncate().child(server))
            // The finder, for those who don't use its keys.
            .child(
                Button::new("find-room")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::Search).text_color(cx.theme().muted_foreground))
                    .tooltip(if cfg!(target_os = "macos") {
                        "Find a room (⌘K)"
                    } else {
                        "Find a room (Ctrl+K)"
                    })
                    .on_click(
                        cx.listener(|this, _, window, cx| this.find_room(&FindRoom, window, cx)),
                    ),
            );

        div()
            .h_full()
            .flex()
            .flex_col()
            .child(top_bar)
            // The sidebar takes the full height of its parent: this one,
            // between the bars.
            .child(div().flex_1().min_h_0().child(sidebar))
            .children(self.update_bar(cx))
            .child(self.me_bar(cx))
    }

    /// Above you, once an update is installed: the only sign of one.
    fn update_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let version = Updater::get(cx)?.read(cx).ready_to_show(cx)?.clone();
        let theme = cx.theme();
        Some(
            div()
                .w(SIDEBAR_WIDTH)
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .bg(theme.sidebar)
                .border_r_1()
                .border_t_1()
                .border_color(theme.sidebar_border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(format!("rockchat {version} is ready")),
                )
                .child(
                    Button::new("restart-to-update")
                        .primary()
                        .xsmall()
                        .label("Restart")
                        .tooltip("Restart into the new version")
                        .on_click(|_, _, cx| updates::restart(cx)),
                ),
        )
    }

    /// The bottom of the sidebar, mirroring the server's bar on top: you,
    /// as a row like the rooms', your @ green while you're online, and a
    /// settings button, as the server's name has the finder's. Clicking you
    /// opens your menu (status, logging out), as wide as you.
    ///
    /// Until you're live (connecting, reconnecting, waiting to retry, and
    /// then until your status is known) or while logging out, your @ is
    /// grey and breathes, so the bar never changes height; the words
    /// ("Reconnecting…") are its tooltip.
    /// Whether the connection's being made or remade right now (not waiting
    /// to try again, nor given up), or you're being logged out.
    fn trying(&self) -> bool {
        match &self.live {
            Live::Connecting { .. } => true,
            Live::Connected { link, .. } => {
                matches!(link, Link::Reconnecting) || self.my_status.is_none() || self.logging_out
            }
            Live::Waiting { .. } | Live::Ended | Live::HandedOver => self.logging_out,
        }
    }

    fn me_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let not_live = self
            .live_status()
            .or(self.logging_out.then(|| "Logging out…".into()))
            // Connected, but your status is still being asked: a plain @
            // now would flash "offline" before turning green.
            .or(self.my_status.is_none().then(|| "Connecting…".into()));
        // Your status isn't live either, so no colour for it then.
        let color = match not_live {
            Some(_) => Some(theme.muted_foreground),
            None => self
                .my_status
                .and_then(|status| theme::status_color(status, cx)),
        };
        let icon =
            Icon::new(IconName::AtSign).when_some(color, |icon, color| icon.text_color(color));
        // Breathing while something's being done about it, for a while:
        // retries can go on for hours offline, and an animation redraws
        // the window every frame. Then, or while waiting to try again, a
        // still faint @; once the session has ended, a still plain one.
        let breathing = not_live.is_some()
            && self
                .trying_since
                .is_some_and(|since| since.elapsed() < BREATHE_FOR);
        let icon = if breathing {
            icon.with_animation(
                "me-not-live",
                Animation::new(Duration::from_millis(1600))
                    .repeat()
                    .with_easing(bounce(ease_in_out)),
                // From faint to full and back. Reduce motion holds the
                // first frame: still faint, so still unlike a live @.
                |icon, delta| icon.opacity(0.3 + 0.7 * delta),
            )
            .into_any_element()
        } else if not_live.is_some() && !matches!(self.live, Live::Ended) {
            icon.opacity(0.3).into_any_element()
        } else {
            icon.into_any_element()
        };
        let name = self
            .user
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.user.username.clone());
        let this = cx.entity().downgrade();
        let me = MeRow::new(icon, name)
            .when_some(not_live, |row, status| {
                row.tooltip(move |window, cx| Tooltip::new(status.clone()).build(window, cx))
            })
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, cx| {
                let Some(workspace) = this.upgrade() else {
                    return menu;
                };
                let current = workspace.read(cx).my_status;
                let picker = workspace.downgrade();
                let menu = menu.min_w(ME_MENU_WIDTH).item(
                    // Disabled so the row as a whole doesn't light up or close
                    // the menu: its @s are the buttons.
                    PopupMenuItem::element(move |_, cx| status_picker(picker.clone(), current, cx))
                        .accessibility_label("Status")
                        .disabled(true),
                );
                let log_out = workspace.downgrade();
                let account = workspace.downgrade();
                menu.separator()
                    .item(PopupMenuItem::new("My account…").on_click(move |_, _, cx| {
                        _ = account.update(cx, |workspace, cx| workspace.open_account(cx));
                    }))
                    // On macOS it's in the app's menu, where Linux has none.
                    .when(!cfg!(target_os = "macos"), |menu| {
                        menu.item(
                            PopupMenuItem::new("Check for updates…")
                                .on_click(|_, _, cx| updates::ask(cx)),
                        )
                    })
                    .item(
                        PopupMenuItem::new("Log out")
                            .danger()
                            .on_click(move |_, window, cx| {
                                _ = log_out.update(cx, |workspace, cx| {
                                    workspace.confirm_log_out(window, cx)
                                });
                            }),
                    )
            });

        // Further in, like the room rows below the tabs.
        div()
            .w(SIDEBAR_WIDTH)
            .h(TOP_BAR_HEIGHT)
            .flex_none()
            .flex()
            .flex_col()
            .justify_center()
            .px_3()
            .bg(theme.sidebar)
            .border_r_1()
            .border_t_1()
            .border_color(theme.sidebar_border)
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(me))
                    .child(
                        Button::new("open-settings")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Settings).text_color(theme.muted_foreground))
                            .tooltip(if cfg!(target_os = "macos") {
                                "Settings (⌘,)"
                            } else {
                                "Settings (Ctrl+,)"
                            })
                            .on_click(|_, _, cx| open_settings(cx)),
                    ),
            )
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
                .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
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
        // A DM's @ takes the other person's status colour.
        let color = self
            .status_of(room)
            .and_then(|status| theme::status_color(status, cx));
        let icon =
            Icon::new(kind_icon(kind)).when_some(color, |icon, color| icon.text_color(color));

        SidebarMenuItem::new(self.room_name(room, cx))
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
            // The window is closing.
            Live::HandedOver => None,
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
            // Never wider than its share: something that can't wrap (a long
            // link in a quote above the composer) would otherwise widen the
            // whole room, pushing your bubbles past the window's edge.
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            // Not `Label`, which sets its own color.
            .children(self.notice.clone().map(|notice| {
                div()
                    .px_4()
                    .py_2()
                    .text_color(cx.theme().danger)
                    .child(notice)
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vim = Settings::get(cx).vim_mode;
        // When the connection started being made: see `me_bar`.
        match (self.trying(), self.trying_since) {
            (true, None) => {
                log::debug!("workspace: connecting, your @ breathes for a while");
                self.trying_since = Some(Instant::now());
            }
            (false, Some(_)) => self.trying_since = None,
            _ => {}
        }
        // In vim mode, keys need somewhere to go: with nothing focused
        // (after a click on a bubble, say), normal mode takes the focus.
        if vim && window.focused(cx).is_none() {
            cx.defer_in(window, |this, window, cx| {
                if window.focused(cx).is_none() {
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }
            });
        }
        div()
            .key_context(if vim { "Workspace vim" } else { "Workspace" })
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &NextMessage, _, cx| this.vim_move(Move::Down, cx)))
            .on_action(cx.listener(|this, _: &PreviousMessage, _, cx| this.vim_move(Move::Up, cx)))
            .on_action(cx.listener(|this, _: &FirstMessage, _, cx| this.vim_move(Move::First, cx)))
            .on_action(cx.listener(|this, _: &LastMessage, _, cx| this.vim_move(Move::Last, cx)))
            .on_action(
                cx.listener(|this, _: &HalfPageDown, _, cx| this.vim_move(Move::HalfPageDown, cx)),
            )
            .on_action(
                cx.listener(|this, _: &HalfPageUp, _, cx| this.vim_move(Move::HalfPageUp, cx)),
            )
            // With no room open, there's nothing to find in: the room
            // finder, as `/` used to open.
            .on_action(cx.listener(|this, _: &FindInRoom, window, cx| {
                if this.open.is_some() {
                    this.on_open_room(cx, |view, cx| view.open_find(window, cx))
                } else {
                    this.find_room(&FindRoom, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &OlderMatch, window, cx| {
                this.on_open_room(cx, |view, cx| view.find_step(true, window, cx))
            }))
            .on_action(cx.listener(|this, _: &NewerMatch, window, cx| {
                this.on_open_room(cx, |view, cx| view.find_step(false, window, cx))
            }))
            // Escape in normal mode: the find bar closes, if it's open.
            .on_action(cx.listener(|this, _: &CloseFind, window, cx| {
                this.on_open_room(cx, |view, cx| view.close_find_in_normal_mode(window, cx))
            }))
            .on_action(cx.listener(|this, _: &ReplyToMessage, window, cx| {
                this.on_open_room(cx, |view, cx| view.reply_at_cursor(window, cx))
            }))
            .on_action(cx.listener(|this, _: &ForwardMessage, window, cx| {
                let forward = this
                    .open
                    .as_ref()
                    .and_then(|view| view.read(cx).forward_at_cursor());
                if let Some(forward) = forward {
                    this.open_finder(Some(forward), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyMessage, window, cx| {
                this.on_open_room(cx, |view, cx| view.copy_at_cursor(window, cx))
            }))
            .on_action(cx.listener(|this, _: &EditMessage, window, cx| {
                this.on_open_room(cx, |view, cx| view.edit_at_cursor(window, cx))
            }))
            .on_action(cx.listener(|this, _: &DeleteMessage, window, cx| {
                this.on_open_room(cx, |view, cx| view.delete_at_cursor(window, cx))
            }))
            .on_action(cx.listener(|this, _: &OpenFromMessage, window, cx| {
                this.on_open_room(cx, |view, cx| view.open_at_cursor(window, cx))
            }))
            .on_action(cx.listener(|this, _: &JumpFromMessage, window, cx| {
                let Some(view) = this.open.clone() else {
                    return;
                };
                match view.read(cx).jump_target_at_cursor() {
                    Some(JumpTarget::Link(link)) => this.go_to_message_link(&link, window, cx),
                    Some(JumpTarget::Here(id)) => {
                        view.update(cx, |view, cx| view.go_to_message(id, window, cx))
                    }
                    None => window.push_notification("This message doesn't answer another.", cx),
                }
            }))
            .on_action(
                cx.listener(|this, _: &NextRoom, window, cx| this.step_room(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousRoom, window, cx| this.step_room(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NextUnreadRoom, window, cx| this.next_unread(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.step_tab(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.step_tab(false, cx)))
            .on_action(cx.listener(|this, _: &ShowKeys, window, cx| this.show_keys(window, cx)))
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
pub fn kind_icon(kind: RoomKind) -> IconName {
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

/// What the sidebar's top bar calls the server: the name its admin set, or
/// its address (without `https://`) if there's none, or it's still the
/// default, which says less than the address.
fn top_bar_name(site_name: Option<&str>, address: &str) -> String {
    let name = site_name
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "Rocket.Chat");
    match name {
        Some(name) => name.to_owned(),
        None => address
            .split_once("://")
            .map_or(address, |(_, host)| host)
            .trim_end_matches('/')
            .to_owned(),
    }
}

/// The statuses you can choose, as Rocket.Chat names them.
const STATUSES: [(UserStatus, &str); 4] = [
    (UserStatus::Online, "Online"),
    (UserStatus::Away, "Away"),
    (UserStatus::Busy, "Busy"),
    (UserStatus::Offline, "Invisible"),
];

/// Your menu's status row: an @ per status in its colour, spread evenly
/// across the menu, yours on a highlight, wider, and spelled out beside its
/// @. Clicking one sets it and closes the menu.
fn status_picker(
    workspace: WeakEntity<Workspace>,
    current: Option<UserStatus>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let ats = STATUSES.iter().map(|&(status, label)| {
        let workspace = workspace.clone();
        let yours = current == Some(status);
        let mut cell = div()
            .id(label)
            .h_6()
            .min_w_0()
            .flex()
            .gap_1()
            .items_center()
            .justify_center()
            .rounded(ITEM_RADIUS)
            .cursor_pointer()
            .hover(|this| this.bg(theme.accent))
            .when(yours, |this| this.bg(theme.accent));
        // Equal shares, yours almost three.
        cell.style().flex_basis = Some(px(0.).into());
        cell.style().flex_grow = Some(if yours { 2.8 } else { 1. });
        cell.on_click(move |_, window, cx| {
            log::debug!("status picked: {label}");
            _ = workspace.update(cx, |workspace, cx| workspace.set_status(status, window, cx));
            window.dispatch_action(Box::new(Cancel), cx);
        })
        .child(Icon::new(IconName::AtSign).text_color(
            // Invisible's @ in grey, not the text's colour, to read as one.
            theme::status_color(status, cx).unwrap_or_else(|| theme::invisible_color(cx)),
        ))
        .when(yours, |this| {
            this.child(
                div()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(label),
            )
        })
    });
    div()
        .w_full()
        .flex()
        .gap_1()
        .py_1()
        .children(ats)
        .into_any_element()
}

/// You in the sidebar's bottom bar: a row drawn like the rooms' (GPUI Kit's
/// sidebar rows: 28 px tall, 8 px in, the accent on hover and while your
/// menu is open), that a menu can open from, which theirs can't.
#[derive(IntoElement)]
struct MeRow {
    base: Stateful<Div>,
    icon: AnyElement,
    label: String,
    open: bool,
}

impl MeRow {
    fn new(icon: AnyElement, label: String) -> Self {
        Self {
            base: div().id("me"),
            icon,
            label,
            open: false,
        }
    }
}

impl Styled for MeRow {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for MeRow {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

/// For its tooltip, while you're not live.
impl StatefulInteractiveElement for MeRow {}

impl gpui_kit::component::Selectable for MeRow {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

/// So your menu can open from it, as from a button.
impl DropdownMenu for MeRow {}

impl RenderOnce for MeRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        self.base
            .w_full()
            .h_7()
            .flex()
            .items_center()
            .gap_x_2()
            .p_2()
            .rounded(ITEM_RADIUS)
            .text_sm()
            .cursor_pointer()
            .hover(|row| {
                row.bg(theme.sidebar_accent.opacity(0.8))
                    .text_color(theme.sidebar_accent_foreground)
            })
            .when(self.open, |row| {
                row.bg(theme.sidebar_accent)
                    .text_color(theme.sidebar_accent_foreground)
            })
            .child(self.icon)
            .child(div().flex_1().min_w_0().truncate().child(self.label))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_server_is_called_by_its_name() {
        use super::top_bar_name;
        let address = "https://chat.example.com/";
        assert_eq!(top_bar_name(Some("Example Chat"), address), "Example Chat");
        assert_eq!(
            top_bar_name(Some("Rocket.Chat"), address),
            "chat.example.com"
        );
        assert_eq!(top_bar_name(Some("  "), address), "chat.example.com");
        assert_eq!(top_bar_name(None, address), "chat.example.com");
    }

    #[test]
    fn key_bindings_parse() {
        assert!(!super::key_bindings().is_empty());
    }
}

/// A message link's parts: `https://server/<kind>/<room>?msg=<id>` gives
/// (kind, room, id). Kind is "channel", "group" or "direct".
fn parse_message_link(link: &str) -> Option<(&str, &str, String)> {
    let (path, query) = link.split_once('?')?;
    let id = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("msg="))?
        .to_owned();
    let mut segments = path.trim_end_matches('/').rsplit('/');
    let room = segments.next()?;
    let kind = segments.next()?;
    Some((kind, room, id))
}

#[cfg(test)]
mod link_tests {
    use super::parse_message_link;

    #[test]
    fn message_links() {
        assert_eq!(
            parse_message_link("https://chat.example.com/group/team?msg=abc"),
            Some(("group", "team", "abc".to_owned()))
        );
        assert_eq!(
            parse_message_link("http://localhost:3000/chat/direct/RID?x=1&msg=m1"),
            Some(("direct", "RID", "m1".to_owned()))
        );
        assert_eq!(
            parse_message_link("https://chat.example.com/channel/general"),
            None
        );
    }
}
