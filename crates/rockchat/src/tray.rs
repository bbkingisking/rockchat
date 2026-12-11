//! The tray icon on Linux: a StatusNotifierItem, as waybar, KDE and GNOME's
//! AppIndicator extension show. Clicking it brings the window back; its menu
//! opens or quits; while something's unread it asks for attention.
//!
//! With a tray shown, Ctrl+W on the main window closes it to the tray:
//! Wayland can't hide a window, so it really closes, and a watcher keeps a
//! connection of its own for notifications and the unread state until the
//! window comes back. Coming back opens a new window from the saved session
//! and the cache, as at launch.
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
use rocketchat_api::realtime::Event;
use rocketchat_api::{Realtime, Session};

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

/// Set while the window is closed to the tray: the watcher.
struct Hidden {
    _watch: Task<()>,
}

impl Global for Hidden {}

/// What the watcher needs from the workspace whose window is closing.
pub struct Handoff {
    pub session: Session,
    pub rooms: Vec<RoomEntry>,
    pub overrides: Entity<Overrides>,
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
    let watch = cx.spawn(async move |cx: &mut AsyncApp| watch(handoff, cx).await);
    // Before the window goes: with no window left, the app would quit.
    cx.set_global(Hidden { _watch: watch });
}

/// Brings the window back: a new one if it was closed to the tray (the
/// watcher stops; the window's workspace takes over), else to the front.
pub fn open(cx: &mut App) {
    if cx.has_global::<Hidden>() {
        log::debug!("tray: opening the window again");
        cx.remove_global::<Hidden>();
        crate::open_main_window(cx);
    } else {
        crate::menus::reopened(cx);
    }
}

/// While the window is closed: notifications as the workspace shows them,
/// and the unread state for the tray, from a connection of its own.
async fn watch(handoff: Handoff, cx: &mut AsyncApp) {
    let Handoff {
        session,
        mut rooms,
        overrides,
    } = handoff;
    loop {
        let attempt = session.clone();
        let connected = crate::tokio_bridge::run(async move {
            let (realtime, events) = Realtime::connect(&attempt).await?;
            realtime.subscribe_room_list().await?;
            realtime.subscribe_notifications().await?;
            Ok::<_, rocketchat_api::Error>((realtime, events))
        })
        .await;
        let (_realtime, mut events) = match connected {
            Ok(connected) => connected,
            Err(error) if error.is_logged_out() => {
                log::debug!("tray watch: logged out, stopping");
                return;
            }
            Err(error) => {
                log::debug!("tray watch: couldn't connect ({error}), trying again later");
                cx.background_executor().timer(WATCH_RETRY).await;
                continue;
            }
        };
        log::debug!("tray watch: connected");
        while let Some(event) = events.next().await {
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
                Event::SubscriptionChanged(subscription) => {
                    room_list::apply_subscription(&mut rooms, subscription)
                }
                Event::RoomChanged(room) => room_list::apply_room(&mut rooms, &room),
                Event::SubscriptionRemoved { room_id } | Event::RoomRemoved { room_id } => {
                    room_list::remove(&mut rooms, &room_id)
                }
                Event::Stopped { error } => {
                    log::debug!("tray watch: connection stopped ({error})");
                    break;
                }
                _ => continue,
            }
            let unread = rooms.iter().filter(|room| room.has_news()).count();
            cx.update(|cx| crate::dock::set_unread(unread, cx));
        }
        cx.background_executor().timer(WATCH_RETRY).await;
    }
}

/// The tray's thread: runs the tray service, passing on attention changes.
fn run(
    requests: async_channel::Sender<Request>,
    attention: mpsc::Receiver<bool>,
    shown: Arc<AtomicBool>,
) {
    let drawn = rasterize(SVG.as_bytes(), &ICON_SIZES).and_then(|icons| {
        Ok((icons, rasterize(lit().as_bytes(), &ICON_SIZES)?))
    });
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
        for (icon, size) in rasterize(SVG.as_bytes(), &ICON_SIZES).unwrap().iter().zip(ICON_SIZES) {
            assert_eq!((icon.width, icon.height), (size as i32, size as i32));
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
            // Some of it opaque (the rocket), some of it clear (around it).
            assert!(icon.data.as_chunks::<4>().0.iter().any(|p| p[0] == 255));
            assert!(icon.data.as_chunks::<4>().0.iter().any(|p| p[0] == 0));
        }
    }

    #[test]
    fn the_flame_lights_up_red() {
        assert!(SVG.contains(FLAME), "the flame's id and fill changed in tray.svg");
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
