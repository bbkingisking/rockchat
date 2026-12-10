//! The interface font, with colour emoji fonts to fall back on.
//!
//! On Linux, GPUI Kit draws through `gpui-pre`, whose text system can't draw
//! COLRv1 emoji: the only kind of Noto Color Emoji Fedora ships, so emoji
//! come out blank. Fonts it can draw (Apple Color Emoji, the older bitmap
//! Noto, Twemoji...) it only uses when named as fallbacks of the font in use.
//! And only with our patched `gpui-pre` (see the workspace `Cargo.toml`):
//! unpatched, it drops a fallback without a Latin "m", as every emoji font is.
//! So the emoji fonts are named here, most wanted first, on each window's
//! root (`Rockchat`, `SettingsWindow`) and on each dialog, which GPUI Kit's
//! `Root` draws outside our views. (As whochats does.)
//!
//! Still black and white: a character the interface font has itself, such as
//! ❤ in Adwaita Sans: the font in use wins over its fallbacks.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, Font, FontFallbacks, Global, font};

/// Colour emoji fonts, most wanted first; those installed are used.
const EMOJI_FONTS: [&str; 5] = [
    "Apple Color Emoji",
    "Noto Color Emoji",
    "Twemoji",
    "JoyPixels",
    "Segoe UI Emoji",
];

/// The emoji fonts installed, from [`EMOJI_FONTS`].
struct EmojiFallbacks(Option<FontFallbacks>);

impl Global for EmojiFallbacks {}

/// Finds the emoji fonts installed, once, at startup.
pub fn init(cx: &mut App) {
    let installed = cx.text_system().all_font_names();
    let fallbacks: Vec<String> = EMOJI_FONTS
        .into_iter()
        .filter(|family| installed.iter().any(|name| name == family))
        .map(str::to_owned)
        .collect();
    log::debug!("fonts: emoji from {fallbacks:?}");
    let fallbacks = (!fallbacks.is_empty()).then(|| FontFallbacks::from_fonts(fallbacks));
    cx.set_global(EmojiFallbacks(fallbacks));
}

/// The interface font (the theme's), with the emoji fonts to fall back on:
/// for `.font(…)` on a window's root or a dialog.
pub fn ui(cx: &App) -> Font {
    let mut ui = font(cx.theme().font_family.clone());
    ui.fallbacks = cx
        .try_global::<EmojiFallbacks>()
        .and_then(|emoji| emoji.0.clone());
    ui
}
