//! The server's logo in the sidebar's top bar, if you've given it one: a
//! WebAssembly module that draws itself (the rules and running it:
//! `logo.rs`). It rests on its first frame, plays its loop while the bar
//! is hovered, and finishes the loop when it isn't.
//!
//! rockchat ships no logos and knows no servers': a logo is a file you put in
//! the server's overrides folder, `logo.wasm` in [`overrides_dir`], put
//! there from Settings → Server.

use std::path::PathBuf;
use std::time::Instant;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::logo::{Frame, Logo};

/// How large it's drawn, a square.
pub const SIZE: Pixels = px(28.);

/// Where your overrides for a server are kept:
/// `~/Library/Application Support/rockchat/overrides/<host>/` on macOS.
/// Not the cache: they're your own, and stay when you log out.
pub fn overrides_dir(server: &str) -> Option<PathBuf> {
    let host = server
        .split_once("://")
        .map_or(server, |(_, rest)| rest)
        .trim_end_matches('/')
        .replace(['/', ':'], "_");
    Some(crate::paths::config_dir()?.join("overrides").join(host))
}

/// The logo's file in a server's overrides folder.
const FILE_NAME: &str = "logo.wasm";

pub struct ServerLogo {
    /// Where the logo's file is, or would be.
    path: Option<PathBuf>,
    logo: Option<Logo>,
    /// The resting frame, and the background it was drawn on.
    resting: Option<(u32, Frame)>,
    /// When the loop started, while it plays.
    playing: Option<Instant>,
    hovered: bool,
    _load: Option<Task<()>>,
}

impl ServerLogo {
    /// Looks for the server's logo, and loads and checks it off the main
    /// thread. No file: no logo, quietly.
    pub fn new(server: &str, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            path: overrides_dir(server).map(|dir| dir.join(FILE_NAME)),
            logo: None,
            resting: None,
            playing: None,
            hovered: false,
            _load: None,
        };
        this.reload(cx);
        this
    }

    /// Forgets the logo shown, and loads the file again.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.logo = None;
        self.resting = None;
        self.playing = None;
        cx.notify();
        let Some(path) = self.path.clone() else {
            return;
        };
        self._load = Some(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let bytes = match std::fs::read(&path) {
                        Ok(bytes) => bytes,
                        Err(_) => {
                            log::debug!("no logo at {}", path.display());
                            return None;
                        }
                    };
                    match Logo::load(&bytes) {
                        Ok(logo) => {
                            log::debug!("logo from {}: a {} s loop", path.display(), logo.length());
                            Some(logo)
                        }
                        Err(error) => {
                            log::warn!("not using the logo at {}: {error}", path.display());
                            None
                        }
                    }
                })
                .await;
            _ = this.update(cx, |this, cx| {
                this.logo = loaded;
                cx.notify();
            });
        }));
    }

    /// Makes the file at `from` the server's logo: checks it against the
    /// spec, and copies it into the overrides folder, so moving or deleting
    /// the original doesn't lose it. Says why, if it isn't a logo.
    pub fn install(&mut self, from: PathBuf, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let Some(to) = self.path.clone() else {
            return Task::ready(Err("there's no folder for settings on this system".into()));
        };
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move {
                let bytes = std::fs::read(&from).map_err(|e| format!("Can't read it: {e}"))?;
                Logo::load(&bytes).map_err(|e| format!("Not a logo: {e}"))?;
                if let Some(dir) = to.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                }
                std::fs::write(&to, &bytes).map_err(|e| e.to_string())?;
                log::debug!("logo copied from {} to {}", from.display(), to.display());
                Ok::<(), String>(())
            })
            .await?;
            _ = this.update(cx, |this, cx| this.reload(cx));
            Ok(())
        })
    }

    /// Deletes the server's logo.
    pub fn remove(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if let Some(path) = &self.path {
            match std::fs::remove_file(path) {
                Ok(()) => log::debug!("logo removed: {}", path.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        self.reload(cx);
        Ok(())
    }

    /// The loop's length if there's a logo (0 for a still one).
    pub fn length(&self) -> Option<f32> {
        self.logo.as_ref().map(Logo::length)
    }

    pub fn is_shown(&self) -> bool {
        self.logo.is_some()
    }

    /// The pointer came onto the bar it's in, or left it. Playing starts on
    /// coming; leaving lets the loop finish. Give it `hovered &&
    /// pointer_in(window)`.
    pub fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.hovered = hovered;
        let can_play = self
            .logo
            .as_ref()
            .is_some_and(|logo| logo.length() > 0. && !logo.is_broken());
        if hovered && can_play && self.playing.is_none() {
            self.playing = Some(Instant::now());
        }
        cx.notify();
    }

    /// The frame to show now, on `background`: the loop's while playing,
    /// the resting one otherwise. `None` if there's no logo (or its resting
    /// frame failed).
    fn frame(&mut self, background: u32, window: &mut Window) -> Option<Frame> {
        let logo = self.logo.as_mut()?;
        if let Some(started) = self.playing {
            let t = started.elapsed().as_secs_f32();
            let length = logo.length();
            // Not hovered: stop at the end of this loop, on the resting frame.
            let done = !(self.hovered && pointer_in(window)) && t >= length;
            if !done {
                match logo.frame(t % length, background) {
                    Ok(frame) => {
                        window.request_animation_frame();
                        return Some(frame);
                    }
                    Err(error) => log::warn!("the logo stopped: {error}"),
                }
            }
            self.playing = None;
        }
        match &self.resting {
            Some((drawn_on, frame)) if *drawn_on == background => Some(frame.clone()),
            _ => {
                // A broken logo can't draw it again: keep the last one.
                if logo.is_broken() {
                    return self.resting.as_ref().map(|(_, frame)| frame.clone());
                }
                match logo.frame(0., background) {
                    Ok(frame) => {
                        self.resting = Some((background, frame.clone()));
                        Some(frame)
                    }
                    Err(error) => {
                        log::warn!("the logo can't draw its resting frame: {error}");
                        self.logo = None;
                        None
                    }
                }
            }
        }
    }
}

/// Whether the pointer is in the window at all, as far as hovering the logo
/// goes. On Linux, GPUI's Wayland code puts the pointer at the window's
/// top-left corner, where the logo is, whenever it re-reads its position
/// with the pointer outside (as on sway when focus moves elsewhere): the
/// bar then counts as hovered until the pointer comes back. On macOS GPUI
/// equates "hovered" with "active", which would stop the logo playing in a
/// window in the background; macOS doesn't have the problem, so it's not
/// asked.
pub fn pointer_in(window: &Window) -> bool {
    !cfg!(target_os = "linux") || window.is_window_hovered()
}

/// 0xRRGGBB, as a logo takes its background.
fn rgb_of(color: Hsla) -> u32 {
    let color = Rgba::from(color);
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u32;
    channel(color.r) << 16 | channel(color.g) << 8 | channel(color.b)
}

impl Render for ServerLogo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = rgb_of(cx.theme().sidebar);
        let Some(frame) = self.frame(background, window) else {
            return div().into_any_element();
        };
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                // The unit square, scaled to the box; nothing outside it.
                let mask = ContentMask { bounds };
                window.with_content_mask(Some(mask), |window| {
                    let size = bounds.size.width.min(bounds.size.height);
                    for polygon in &frame.polygons {
                        let points: Vec<Point<Pixels>> = polygon
                            .points
                            .iter()
                            .map(|&[x, y]| bounds.origin + point(size * x, size * y))
                            .collect();
                        let mut path = PathBuilder::fill();
                        path.add_polygon(&points, true);
                        if let Ok(path) = path.build() {
                            window.paint_path(path, rgba(polygon.color));
                        }
                    }
                });
            },
        )
        .flex_none()
        .size(SIZE)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::overrides_dir;

    #[test]
    fn a_folder_per_server() {
        let dir = overrides_dir("https://chat.example.com/").unwrap();
        assert!(dir.ends_with("rockchat/overrides/chat.example.com"));
        let dir = overrides_dir("http://localhost:3000").unwrap();
        assert!(dir.ends_with("rockchat/overrides/localhost_3000"));
    }
}
