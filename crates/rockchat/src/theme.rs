//! rockchat's look: a light and a dark theme on Cinny's palette, in
//! `themes/rockchat.json`, in the OS's own interface font (`.SystemUIFont`,
//! GPUI's name for it: San Francisco on macOS). Which theme shows, and the
//! text size, are settings (`settings.rs`).
//!
//! The themes' `highlight` sections colour code blocks (`code_highlight.rs`).
//! Code sits on both kinds of bubble, so each colour is picked to be easy to
//! read on both: at least 4.5:1 against them, in a code block and not (inline
//! `code` is in the number colour), which a test checks.

use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeSet};
use gpui_kit::{App, Hsla, rgb, white};
use rocketchat_api::user::UserStatus;

const THEMES: &str = include_str!("../themes/rockchat.json");

/// The colour of someone's @ for their status: green online, yellow away,
/// red busy. `None` offline: the @ keeps the colour of the text around it.
/// Our own, not the theme's `green`/`yellow`/`red`, which GPUI Kit also uses
/// for warnings and errors; bright in both modes, so away and busy differ at
/// a glance.
pub fn status_color(status: UserStatus, cx: &App) -> Option<Hsla> {
    let [online, away, busy] = if cx.theme().mode.is_dark() {
        STATUS_DARK
    } else {
        STATUS_LIGHT
    };
    let color = match status {
        UserStatus::Online => online,
        UserStatus::Away => away,
        UserStatus::Busy => busy,
        UserStatus::Offline | UserStatus::Unknown => return None,
    };
    Some(rgb(color).into())
}

/// Online, away, busy.
const STATUS_DARK: [u32; 3] = [0x34D399, 0xF3BE08, 0xF5455C];
const STATUS_LIGHT: [u32; 3] = [0x10B981, 0xE0A800, 0xEF3E55];

/// The grey of "Invisible" in your menu, where an @ in the text's colour
/// wouldn't read as a choice.
pub fn invisible_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        rgb(0xB3B3B3).into()
    } else {
        rgb(0x8A8A8A).into()
    }
}

/// Makes our themes the ones for light and dark mode.
/// Call after GPUI Kit's `init`; the next switch to a mode
/// (`Theme::sync_system_appearance`) uses them.
pub fn install(cx: &mut App) {
    let set: ThemeSet = match serde_json::from_str(THEMES) {
        Ok(set) => set,
        // Built in and tested, so this shouldn't happen; GPUI Kit's own
        // themes stay in use if it does.
        Err(error) => {
            log::warn!("couldn't read the built-in themes: {error}");
            return;
        }
    };
    Theme::update(cx, |theme| {
        for config in set.themes {
            if config.mode.is_dark() {
                theme.dark_theme = Rc::new(config);
            } else {
                theme.light_theme = Rc::new(config);
            }
        }
    });
}

/// The bubble behind your own messages: an indigo blue in the dark, a light
/// blue in the light. (Theme files have no name for it.)
pub fn bubble_mine(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        rgb(MINE_DARK).into()
    } else {
        rgb(MINE_LIGHT).into()
    }
}

const MINE_DARK: u32 = 0x283E73;
const MINE_LIGHT: u32 = 0xC4D0E9;

/// The text on your own bubbles: pure white in the dark, to stand out on the
/// tint; the usual text colour in the light.
pub fn bubble_mine_text(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        white()
    } else {
        cx.theme().foreground
    }
}

/// The bubble behind others' messages: a grey a step lighter than the room.
pub fn bubble_theirs(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        rgb(THEIRS_DARK).into()
    } else {
        rgb(THEIRS_LIGHT).into()
    }
}

const THEIRS_DARK: u32 = 0x363636;
const THEIRS_LIGHT: u32 = 0xDEDEDE;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::Rgba;

    #[test]
    fn themes_read_one_light_one_dark() {
        let set: ThemeSet = serde_json::from_str(THEMES).unwrap();
        let dark: Vec<bool> = set.themes.iter().map(|t| t.mode.is_dark()).collect();
        assert_eq!(dark, [false, true]);
    }

    /// Contrast between two colours, from 1 (the same) to 21 (black and
    /// white), as WCAG measures it.
    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let luminance = |c: Rgba| {
            let linear = |v: f32| {
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `over` laid on `under` at `opacity`.
    fn blend(under: Rgba, over: Rgba, opacity: f32) -> Rgba {
        let mix = |u: f32, o: f32| u * (1. - opacity) + o * opacity;
        Rgba {
            r: mix(under.r, over.r),
            g: mix(under.g, over.g),
            b: mix(under.b, over.b),
            a: 1.,
        }
    }

    #[test]
    fn code_colours_read_on_both_bubbles() {
        let set: ThemeSet = serde_json::from_str(THEMES).unwrap();
        for theme in &set.themes {
            let dark = theme.mode.is_dark();
            let text = |mine| -> Rgba {
                match (dark, mine) {
                    (true, true) => white().into(),
                    _ => Rgba::try_from(theme.colors.foreground.as_deref().unwrap()).unwrap(),
                }
            };
            let bubbles = if dark {
                [(MINE_DARK, true), (THEIRS_DARK, false)]
            } else {
                [(MINE_LIGHT, true), (THEIRS_LIGHT, false)]
            };
            let syntax = &theme.highlight.as_ref().unwrap().syntax;
            for (name, colour) in serde_json::to_value(syntax).unwrap().as_object().unwrap() {
                let Some(colour) = colour["color"].as_str() else {
                    continue;
                };
                let colour = Rgba::try_from(colour).unwrap();
                // On the bubble itself (inline `code`), and as
                // `formatting::Look` tints a code block's background.
                for (bubble, mine) in bubbles {
                    for tint in [0., 0.12] {
                        let background = blend(rgb(bubble), text(mine), tint);
                        let contrast = contrast(colour, background);
                        assert!(
                            contrast >= 4.5,
                            "{}: {name} is {contrast:.1}:1 on {bubble:06X}, tinted {tint}",
                            theme.name
                        );
                    }
                }
            }
        }
    }
}
