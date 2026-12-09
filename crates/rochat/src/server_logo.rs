//! The server's logo in the sidebar's top bar, if you've given it one: a
//! WebAssembly module that draws itself (`docs/logo-spec.md`, run by the
//! `logo` crate). It rests on its first frame, plays its loop while the bar
//! is hovered, and finishes the loop when it isn't.
//!
//! rochat ships no logos and knows no servers': a logo is a file you put in
//! the server's overrides folder, `logo.wasm` in [`overrides_dir`].

use std::path::PathBuf;
use std::time::Instant;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use logo::{Frame, Logo};

/// How large it's drawn, a square.
pub const SIZE: Pixels = px(28.);

/// Where your overrides for a server are kept:
/// `~/Library/Application Support/rochat/overrides/<host>/` on macOS.
/// Not the cache: they're your own, and stay when you log out.
pub fn overrides_dir(server: &str) -> Option<PathBuf> {
    let host = server
        .split_once("://")
        .map_or(server, |(_, rest)| rest)
        .trim_end_matches('/')
        .replace(['/', ':'], "_");
    Some(
        dirs::config_dir()?
            .join("rochat")
            .join("overrides")
            .join(host),
    )
}

pub struct ServerLogo {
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
        let path = overrides_dir(server).map(|dir| dir.join("logo.wasm"));
        let load = path.map(|path| {
            cx.spawn(async move |this, cx| {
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
                                log::debug!(
                                    "logo from {}: a {} s loop",
                                    path.display(),
                                    logo.length()
                                );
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
            })
        });
        Self {
            logo: None,
            resting: None,
            playing: None,
            hovered: false,
            _load: load,
        }
    }

    pub fn is_shown(&self) -> bool {
        self.logo.is_some()
    }

    /// The pointer came onto the bar it's in, or left it. Playing starts on
    /// coming; leaving lets the loop finish.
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
            let done = !self.hovered && t >= length;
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
        assert!(dir.ends_with("rochat/overrides/chat.example.com"));
        let dir = overrides_dir("http://localhost:3000").unwrap();
        assert!(dir.ends_with("rochat/overrides/localhost_3000"));
    }
}
