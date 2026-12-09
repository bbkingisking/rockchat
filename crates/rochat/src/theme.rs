//! rochat's look: a light and a dark theme after Cinny's colours, in
//! `themes/cinny.json`, and Cinny's typeface, Inter, all built into the app.
//! Which theme shows follows the OS.

use std::borrow::Cow;
use std::rc::Rc;

use gpui_kit::App;
use gpui_kit::component::{Theme, ThemeSet};

const THEMES: &str = include_str!("../themes/cinny.json");

/// Inter (SIL Open Font License, see `fonts/Inter-LICENSE.txt`), in the
/// weights and style we use. Static files, one per weight, rather than the
/// variable font: every platform's text system handles those.
const FONTS: [&[u8]; 5] = [
    include_bytes!("../fonts/Inter-Regular.ttf"),
    include_bytes!("../fonts/Inter-Italic.ttf"),
    include_bytes!("../fonts/Inter-Medium.ttf"),
    include_bytes!("../fonts/Inter-SemiBold.ttf"),
    include_bytes!("../fonts/Inter-Bold.ttf"),
];

/// Loads our fonts and makes our themes the ones for light and dark mode.
/// Call after GPUI Kit's `init`; the next switch to a mode
/// (`Theme::sync_system_appearance`) uses them.
pub fn install(cx: &mut App) {
    // Without them the themes' "Inter" isn't found and the system font shows.
    let fonts = FONTS.iter().map(|&font| Cow::Borrowed(font)).collect();
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        eprintln!("couldn't load the built-in fonts: {error}");
    }
    // A family the text system can't find quietly becomes the system font,
    // so check (in development builds; listing every font takes a moment).
    if cfg!(debug_assertions)
        && !cx
            .text_system()
            .all_font_names()
            .iter()
            .any(|name| name == "Inter")
    {
        eprintln!("the built-in Inter font isn't available; text falls back to the system font");
    }

    let set: ThemeSet = match serde_json::from_str(THEMES) {
        Ok(set) => set,
        // Built in and tested, so this shouldn't happen; GPUI Kit's own
        // themes stay in use if it does.
        Err(error) => {
            eprintln!("couldn't read the built-in themes: {error}");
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
