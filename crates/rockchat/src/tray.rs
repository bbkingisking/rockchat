//! The tray icon on Linux: a StatusNotifierItem, as waybar, KDE and GNOME's
//! AppIndicator extension show. Clicking it brings the window back; its menu
//! opens or quits; while something's unread it asks for attention.
//!
//! With a tray shown, Ctrl+W on the main window closes it to the tray:
//! Wayland can't hide a window, so it really closes, and a watcher keeps a
//! connection of its own for notifications and the unread state until the
//! window comes back. Coming back opens a new window from the saved session
//! and the cache, as at launch, and hands it the watcher's connection, so
//! it doesn't connect again.
//!
//! The icon is a plain rocket of its own (the app icon is too detailed for
//! a bar), drawn from its SVG at a few sizes and sent as pixels, so nothing
//! needs installing in an icon theme. While something's unread its flame
//! lights up red. Started on a thread of its
//! own: D-Bus must never delay the window, and without a tray host (or
//! D-Bus) rockchat just has no tray.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use gpui_kit::{App, AsyncApp, Entity, Global, Task};
use ksni::blocking::TrayMethods as _;
use resvg::{tiny_skia, usvg};
use rocketchat_api::realtime::{Event, Events};
use rocketchat_api::user::UserStatus;
use rocketchat_api::{Realtime, Session};

use crate::handover::{Step, unless_given_back};

use crate::overrides::Overrides;
use crate::room_list::{self, RoomEntry};

const SVG: &str = include_str!("../assets/tray.svg");
/// The flame in [`SVG`], and how it looks while something's unread.
const FLAME: &str = r##"id="flame" fill="#e6e9f2""##;
const FLAME_LIT: &str = r##"id="flame" fill="#e0433a""##;
const ICON_SIZES: [u32; 5] = [16, 24, 32, 48, 64];
/// How long the watcher waits before connecting again after losing the server.
const WATCH_RETRY: Duration = Duration::from_secs(30);

/// What the tray asks of the app, from its own thread.
enum Request {
    Open,
    Quit,
}

/// The running tray: how to change it, and whether a host shows it.
struct Tray {
    /// To the tray's thread: needs attention or not.
    attention: mpsc::Sender<bool>,
    /// What it was last told, so it's only told changes.
    last: std::cell::Cell<Option<bool>>,
    /// Whether a tray host (the bar) shows the icon now.
    shown: Arc<AtomicBool>,
}

impl Global for Tray {}

/// Set while the window is closed to the tray: the watcher, and how to ask
/// it for its connection back.
struct Hidden {
    watch: Task<Option<Connection>>,
    give_back: async_channel::Sender<()>,
}

impl Global for Hidden {}

/// The watcher's live connection, handed to the window coming back, with
/// your status as last heard.
pub struct Connection {
    server: String,
    realtime: Realtime,
    events: Events,
    my_status: Option<UserStatus>,
}

/// Set while the window comes back from the tray: its connection, if the
/// watcher had one, for its workspace to take ([`take_connection`]).
struct Returning(Option<Connection>);

impl Global for Returning {}

/// The connection the tray kept while the window was closed, if it's to
/// `server` as `user_id` (the login the window is opening).
pub fn take_connection(
    server: &str,
    user_id: &str,
    cx: &mut App,
) -> Option<(Realtime, Events, Option<UserStatus>)> {
    let connection = cx.try_global::<Returning>()?;
    let matches = connection.0.as_ref().is_some_and(|connection| {
        connection.server == server && connection.realtime.user_id() == user_id
    });
    let connection = cx.remove_global::<Returning>().0?;
    if !matches {
        log::debug!("tray: the kept connection is another login's; dropping it");
        return None;
    }
    Some((connection.realtime, connection.events, connection.my_status))
}

/// What the watcher needs from the workspace whose window is closing.
pub struct Handoff {
    pub session: Session,
    pub rooms: Vec<RoomEntry>,
    pub overrides: Entity<Overrides>,
    /// The window's connection, if it was open: its handle, and the task
    /// that was reading its events, which gives them back once it stops.
    pub connection: Option<(Realtime, Task<Option<Events>>)>,
    /// Your status, as the window knew it.
    pub my_status: Option<UserStatus>,
}

/// Starts the tray, once at launch. Does nothing visible without a host.
pub fn start(cx: &mut App) {
    let (requests, requested) = async_channel::unbounded();
    let (attention, attention_changes) = mpsc::channel();
    let shown = Arc::new(AtomicBool::new(false));
    let thread_shown = shown.clone();
    let started = std::thread::Builder::new()
        .name("rockchat-tray".into())
        .spawn(move || run(requests, attention_changes, thread_shown));
    if let Err(error) = started {
        log::warn!("tray: couldn't start its thread: {error}");
        return;
    }
    cx.set_global(Tray {
        attention,
        last: std::cell::Cell::new(None),
        shown,
    });
    // Its requests, on the app's thread.
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(request) = requested.recv().await {
            cx.update(|cx| match request {
                Request::Open => open(cx),
                Request::Quit => {
                    log::debug!("tray: quit");
                    cx.quit();
                }
            });
        }
    })
    .detach();
}

/// Whether a tray host shows rockchat's icon now: only then does closing the
/// window send it there.
pub fn shown(cx: &App) -> bool {
    cx.try_global::<Tray>()
        .is_some_and(|tray| tray.shown.load(Ordering::Relaxed))
}

/// Asks for attention while something's unread (how is up to the bar).
pub fn set_attention(attention: bool, cx: &App) {
    let Some(tray) = cx.try_global::<Tray>() else {
        return;
    };
    if tray.last.replace(Some(attention)) != Some(attention) {
        log::debug!("tray: attention {attention}");
        _ = tray.attention.send(attention);
    }
}

/// Whether the window is closed to the tray.
pub fn hidden(cx: &App) -> bool {
    cx.has_global::<Hidden>()
}

/// Closes the main window to the tray, keeping watch with `handoff`.
pub fn hide(handoff: Handoff, cx: &mut App) {
    log::debug!("tray: closing the window to the tray");
    let (give_back, given_back) = async_channel::bounded(1);
    let watch = cx.spawn(async move |cx: &mut AsyncApp| watch(handoff, given_back, cx).await);
    // Before the window goes: with no window left, the app would quit.
    cx.set_global(Hidden { watch, give_back });
}

/// Brings the window back: a new one if it was closed to the tray (the
/// watcher stops and hands over its connection; the window's workspace
/// takes over), else to the front.
pub fn open(cx: &mut App) {
    if !cx.has_global::<Hidden>() {
        crate::menus::reopened(cx);
        return;
    }
    log::debug!("tray: opening the window again");
    let Hidden { watch, give_back } = cx.remove_global::<Hidden>();
    _ = give_back.try_send(());
    cx.spawn(async move |cx: &mut AsyncApp| {
        let connection = watch.await;
        log::debug!(
            "tray: {}",
            if connection.is_some() {
                "handing the window the connection kept meanwhile"
            } else {
                "no connection kept: the window connects afresh"
            }
        );
        cx.update(|cx| {
            cx.set_global(Returning(connection));
            crate::open_main_window(cx);
        });
    })
    .detach();
}

/// While the window is closed: notifications as the workspace shows them,
/// and the unread state for the tray, from a connection of its own. Asked
/// through `give_back`, it stops and returns that connection (if it's up),
/// for the window coming back.
async fn watch(
    handoff: Handoff,
    give_back: async_channel::Receiver<()>,
    cx: &mut AsyncApp,
) -> Option<Connection> {
    let Handoff {
        session,
        mut rooms,
        overrides,
        connection,
        mut my_status,
    } = handoff;
    // The window's connection, once its reader lets go of the events.
    let mut kept = match connection {
        Some((realtime, reading)) => reading.await.map(|events| (realtime, events)),
        None => None,
    };
    loop {
        let (realtime, events) = match kept.take() {
            Some(kept) => {
                log::debug!("tray watch: keeping the window's connection");
                kept
            }
            None => match connect(&session, &give_back).await {
                Connect::Up(connected) => connected,
                Connect::Stop => return None,
                Connect::Failed => {
                    if wait_or_give_back(&give_back, cx).await {
                        return None;
                    }
                    continue;
                }
            },
        };
        let followed = follow(
            realtime,
            events,
            &session,
            &mut rooms,
            &overrides,
            &mut my_status,
            &give_back,
            cx,
        );
        if let Some(given) = followed.await {
            return Some(given);
        }
        if wait_or_give_back(&give_back, cx).await {
            return None;
        }
    }
}

/// How connecting went.
enum Connect {
    Up((Realtime, Events)),
    /// Logged out, or the connection was asked for before there was one.
    Stop,
    /// To try again later.
    Failed,
}

/// A connection of the watcher's own, following what it needs.
async fn connect(session: &Session, give_back: &async_channel::Receiver<()>) -> Connect {
    let attempt = session.clone();
    let connecting = crate::tokio_bridge::run(async move {
        let (realtime, events) = Realtime::connect(&attempt).await?;
        realtime.subscribe_room_list().await?;
        realtime.subscribe_notifications().await?;
        Ok::<_, rocketchat_api::Error>((realtime, events))
    });
    match unless_given_back(connecting, give_back).await {
        Step::GiveBack => Connect::Stop,
        Step::Done(Ok(connected)) => {
            log::debug!("tray watch: connected");
            Connect::Up(connected)
        }
        Step::Done(Err(error)) if error.is_logged_out() => {
            log::debug!("tray watch: logged out, stopping");
            Connect::Stop
        }
        Step::Done(Err(error)) => {
            log::debug!("tray watch: couldn't connect ({error}), trying again later");
            Connect::Failed
        }
    }
}

/// Waits before connecting again; `true` if asked for the connection meanwhile.
async fn wait_or_give_back(give_back: &async_channel::Receiver<()>, cx: &mut AsyncApp) -> bool {
    let waiting = cx.background_executor().timer(WATCH_RETRY);
    matches!(unless_given_back(waiting, give_back).await, Step::GiveBack)
}

/// Shows notifications and keeps the unread state (and your status) from a
/// connection's events, until it's lost (`None`) or asked for back: then
/// returns it.
#[allow(clippy::too_many_arguments)]
async fn follow(
    realtime: Realtime,
    mut events: Events,
    session: &Session,
    rooms: &mut Vec<RoomEntry>,
    overrides: &Entity<Overrides>,
    my_status: &mut Option<UserStatus>,
    give_back: &async_channel::Receiver<()>,
    cx: &mut AsyncApp,
) -> Option<Connection> {
    loop {
        let event = match unless_given_back(events.next(), give_back).await {
            Step::GiveBack => {
                log::debug!("tray watch: handing over the connection");
                return Some(Connection {
                    server: session.client().server().to_owned(),
                    realtime,
                    events,
                    my_status: *my_status,
                });
            }
            Step::Done(Some(event)) => event,
            Step::Done(None) => return None,
        };
        match event {
            Event::Notification(notification) => {
                cx.update(|cx| {
                    let overrides = overrides.read(cx);
                    let name = notification
                        .sender_id
                        .as_deref()
                        .and_then(|id| overrides.person_name(id));
                    crate::notifications::show(&notification, name, cx);
                });
                continue;
            }
            // Only on the window's connection, which follows presence.
            Event::UserStatus(presence) => {
                if presence.user_id == realtime.user_id() {
                    *my_status = Some(presence.status);
                }
                continue;
            }
            Event::SubscriptionChanged(subscription) => {
                room_list::apply_subscription(rooms, subscription)
            }
            Event::RoomChanged(room) => room_list::apply_room(rooms, &room),
            Event::SubscriptionRemoved { room_id } | Event::RoomRemoved { room_id } => {
                room_list::remove(rooms, &room_id)
            }
            Event::Stopped { error } => {
                log::debug!("tray watch: connection stopped ({error})");
                return None;
            }
            _ => continue,
        }
        let unread = rooms.iter().filter(|room| room.has_news()).count();
        cx.update(|cx| crate::dock::set_unread(unread, cx));
    }
}

/// The tray's thread: runs the tray service, passing on attention changes.
fn run(
    requests: async_channel::Sender<Request>,
    attention: mpsc::Receiver<bool>,
    shown: Arc<AtomicBool>,
) {
    let drawn = rasterize(SVG.as_bytes(), &ICON_SIZES)
        .and_then(|icons| Ok((icons, rasterize(lit().as_bytes(), &ICON_SIZES)?)));
    let (icons, lit) = match drawn {
        Ok(drawn) => drawn,
        Err(error) => {
            log::warn!("tray: couldn't draw the icon: {error}");
            return;
        }
    };
    let icon = Icon {
        icons,
        lit,
        attention: false,
        requests,
        shown: shown.clone(),
    };
    // No host now: no tray (one starting later isn't waited for).
    let handle = match icon.spawn() {
        Ok(handle) => handle,
        Err(error) => {
            log::info!("tray: none ({error})");
            return;
        }
    };
    shown.store(true, Ordering::Relaxed);
    log::debug!("tray: shown");
    while let Ok(needs) = attention.recv() {
        handle.update(|icon| icon.attention = needs);
    }
}

/// The tray item ksni serves.
struct Icon {
    icons: Vec<ksni::Icon>,
    /// With the flame lit: while something's unread.
    lit: Vec<ksni::Icon>,
    attention: bool,
    requests: async_channel::Sender<Request>,
    shown: Arc<AtomicBool>,
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "rockchat".into()
    }

    fn title(&self) -> String {
        "rockchat".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Communications
    }

    // The lit icon as the icon itself, not only the attention icon: not
    // every bar shows that one (waybar only marks the item).
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        if self.attention {
            self.lit.clone()
        } else {
            self.icons.clone()
        }
    }

    fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.lit.clone()
    }

    fn status(&self) -> ksni::Status {
        if self.attention {
            ksni::Status::NeedsAttention
        } else {
            ksni::Status::Active
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        _ = self.requests.try_send(Request::Open);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            ksni::menu::StandardItem {
                label: "Open rockchat".into(),
                activate: Box::new(|icon: &mut Self| {
                    _ = icon.requests.try_send(Request::Open);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            ksni::menu::StandardItem {
                label: "Quit".into(),
                activate: Box::new(|icon: &mut Self| {
                    _ = icon.requests.try_send(Request::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_online(&self) {
        log::debug!("tray: the host is back");
        self.shown.store(true, Ordering::Relaxed);
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        log::debug!("tray: the host went away ({reason:?})");
        self.shown.store(false, Ordering::Relaxed);
        // Keep serving: it may come back (a restarted bar).
        true
    }
}

/// The icon with its flame lit.
fn lit() -> String {
    SVG.replace(FLAME, FLAME_LIT)
}

/// The SVG at each size, as the straight-alpha ARGB pixels (network byte
/// order) StatusNotifierItem wants.
fn rasterize(svg: &[u8], sizes: &[u32]) -> Result<Vec<ksni::Icon>, String> {
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).map_err(|e| e.to_string())?;
    sizes
        .iter()
        .map(|&size| {
            let mut pixmap = tiny_skia::Pixmap::new(size, size)
                .ok_or_else(|| format!("couldn't make a {size} px picture"))?;
            let scale = size as f32 / tree.size().width().max(tree.size().height());
            let transform = tiny_skia::Transform::from_translate(
                (size as f32 - tree.size().width() * scale) / 2.,
                (size as f32 - tree.size().height() * scale) / 2.,
            )
            .pre_scale(scale, scale);
            resvg::render(&tree, transform, &mut pixmap.as_mut());
            // tiny-skia keeps premultiplied RGBA.
            let data = pixmap
                .pixels()
                .iter()
                .flat_map(|pixel| {
                    let pixel = pixel.demultiply();
                    [pixel.alpha(), pixel.red(), pixel.green(), pixel.blue()]
                })
                .collect();
            Ok(ksni::Icon {
                width: size as i32,
                height: size as i32,
                data,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_draws_at_every_size() {
        for (icon, size) in rasterize(SVG.as_bytes(), &ICON_SIZES)
            .unwrap()
            .iter()
            .zip(ICON_SIZES)
        {
            assert_eq!((icon.width, icon.height), (size as i32, size as i32));
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
            // Some of it opaque (the rocket), some of it clear (around it).
            assert!(icon.data.as_chunks::<4>().0.iter().any(|p| p[0] == 255));
            assert!(icon.data.as_chunks::<4>().0.iter().any(|p| p[0] == 0));
        }
    }

    #[test]
    fn the_flame_lights_up_red() {
        assert!(
            SVG.contains(FLAME),
            "the flame's id and fill changed in tray.svg"
        );
        // Opaque and much redder than it is green: the flame, lit.
        let red = |icon: &ksni::Icon| {
            icon.data
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] == 255 && p[1] > 200 && p[2] < 100)
        };
        let unlit = rasterize(SVG.as_bytes(), &[32]).unwrap();
        let lit = rasterize(lit().as_bytes(), &[32]).unwrap();
        assert!(!red(&unlit[0]));
        assert!(red(&lit[0]));
    }

    #[test]
    fn pixels_are_straight_argb() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><path fill="#804020" fill-opacity="0.5" d="M0 0h1v1H0z"/></svg>"##;
        assert_eq!(rasterize(svg, &[1]).unwrap()[0].data, [128, 128, 64, 32]);
    }
}
