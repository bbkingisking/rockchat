//! rockchat's look: a light and a dark theme after Cinny's colours, in
//! `themes/cinny.json`, in the OS's own interface font (`.SystemUIFont`,
//! GPUI's name for it: San Francisco on macOS). Which theme shows, and the
//! text size, are settings (`settings.rs`).

use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeSet};
use gpui_kit::{App, Hsla, rgb, white};

const THEMES: &str = include_str!("../themes/cinny.json");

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
        rgb(0x283E73).into()
    } else {
        rgb(0xC4D0E9).into()
    }
}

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
        rgb(0x363636).into()
    } else {
        rgb(0xDEDEDE).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_read_one_light_one_dark() {
        let set: ThemeSet = serde_json::from_str(THEMES).unwrap();
        let dark: Vec<bool> = set.themes.iter().map(|t| t.mode.is_dark()).collect();
        assert_eq!(dark, [false, true]);
    }
}
