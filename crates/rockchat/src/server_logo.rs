//! The server's logo in the sidebar's top bar, if you've given it one: a
//! WebAssembly module that draws itself (the rules and running it:
//! `logo.rs`). It rests on its first frame, plays its loop while the bar
//! is hovered, and finishes the loop when it isn't.
//!
//! rockchat ships no logos and knows no servers': which file is the logo is
//! the `server_logo` setting. One chosen in the settings window is copied
//! into `logos/` in the config folder ([`keep`]); a path written into
//! `settings.yaml` by hand is used where it is.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::logo::{Frame, Logo};
use crate::settings::{self, Settings};

/// How large it's drawn, a square.
pub const SIZE: Pixels = px(28.);

/// Where chosen logos are copied to, in the config folder.
const FOLDER: &str = "logos";

/// The file a `server_logo` setting means: from the config folder, unless
/// it's a full path or starts with `~/`.
fn resolve(path: &Path) -> Option<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) => Some(dirs::home_dir()?.join(rest)),
        // Joining a full path gives that path.
        Err(_) => Some(crate::paths::config_dir()?.join(path)),
    }
}

/// Checks the file at `from` against the spec and copies it into the config
/// folder under its own name, so moving or deleting the original doesn't
/// lose it. The path to set, or why it isn't a logo. Reads and writes files:
/// not for the main thread.
pub fn keep(from: &Path) -> Result<PathBuf, String> {
    let bytes = std::fs::read(from).map_err(|e| format!("Can't read it: {e}"))?;
    Logo::load(&bytes).map_err(|e| format!("Not a logo: {e}"))?;
    let name = from.file_name().ok_or("It has no file name.")?;
    // As text, since that's how it's kept in settings.yaml.
    let path = Path::new(FOLDER).join(name.to_string_lossy().as_ref());
    let to = resolve(&path).ok_or("There's no folder for settings on this system.")?;
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("Can't copy it: {e}"))?;
    }
    std::fs::write(&to, &bytes).map_err(|e| format!("Can't copy it: {e}"))?;
    log::debug!("logo copied from {} to {}", from.display(), to.display());
    Ok(path)
}

pub struct ServerLogo {
    /// The `server_logo` setting, as last followed.
    path: Option<PathBuf>,
    logo: Option<Logo>,
    /// Why the file the setting names isn't shown.
    problem: Option<String>,
    /// The resting frame, and the background it was drawn on.
    resting: Option<(u32, Frame)>,
    /// When the loop started, while it plays.
    playing: Option<Instant>,
    hovered: bool,
    _load: Option<Task<()>>,
    _setting: Subscription,
}

impl ServerLogo {
    /// Loads the logo the `server_logo` setting names, and follows the
    /// setting from then on.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            path: Settings::get(cx).server_logo.clone(),
            logo: None,
            problem: None,
            resting: None,
            playing: None,
            hovered: false,
            _load: None,
            _setting: cx.observe(&settings::store(cx), |this, _, cx| {
                let path = &Settings::get(cx).server_logo;
                if *path != this.path {
                    this.path = path.clone();
                    this.reload(cx);
                }
            }),
        };
        this.reload(cx);
        this
    }

    /// Loads the file again, checking it off the main thread. By itself only
    /// when the setting changes: call it when the file has.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.logo = None;
        self.problem = None;
        self.resting = None;
        self.playing = None;
        self._load = None;
        cx.notify();
        let Some(path) = self.path.as_deref().and_then(resolve) else {
            log::debug!("no server logo set");
            return;
        };
        self._load = Some(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let loaded = std::fs::read(&path)
                        .map_err(|e| format!("Can't read {}: {e}", path.display()))
                        .and_then(|bytes| {
                            Logo::load(&bytes)
                                .map_err(|e| format!("{} isn't a logo: {e}", path.display()))
                        });
                    match &loaded {
                        Ok(logo) => {
                            log::debug!("logo from {}: a {} s loop", path.display(), logo.length())
                        }
                        Err(problem) => log::warn!("no server logo: {problem}"),
                    }
                    loaded
                })
                .await;
            _ = this.update(cx, |this, cx| {
                match loaded {
                    Ok(logo) => this.logo = Some(logo),
                    Err(problem) => this.problem = Some(problem),
                }
                cx.notify();
            });
        }));
    }

    /// Why the file the setting names isn't shown, if it isn't.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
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
    use std::path::{Path, PathBuf};

    use super::resolve;

    #[test]
    fn where_a_logo_is() {
        let config = crate::paths::config_dir().unwrap();
        let home = dirs::home_dir().unwrap();
        let at = |path: &str| resolve(Path::new(path)).unwrap();
        assert_eq!(at("logos/a.wasm"), config.join("logos/a.wasm"));
        assert_eq!(at("~/a.wasm"), home.join("a.wasm"));
        assert_eq!(at("/logos/a.wasm"), PathBuf::from("/logos/a.wasm"));
    }
}
