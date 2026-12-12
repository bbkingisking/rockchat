//! Rocket.Chat's names for the standard emoji: JoyPixels' short names
//! (`slight_smile`, `thumbsup_tone3`), what its picker writes and the only
//! ones its server takes as reactions. Most are GitHub's names (from the
//! `emojis` crate) or Unicode's (`smiling face` → `smiling_face`); the rest
//! are listed in `data/emoji-names.tsv`, made by `examples/emoji-names.rs`.
//!
//! Only `emojis` and std in here: the dummy server shares this file.

use std::collections::HashMap;
use std::sync::OnceLock;

/// The newest emoji JoyPixels has, so the server knows: the picker offers
/// none newer.
pub const NEWEST: emojis::UnicodeVersion = emojis::UnicodeVersion::new(17, 0);

const SKIN_TONES: [emojis::SkinTone; 5] = [
    emojis::SkinTone::Light,
    emojis::SkinTone::MediumLight,
    emojis::SkinTone::Medium,
    emojis::SkinTone::MediumDark,
    emojis::SkinTone::Dark,
];

/// A Unicode name as a short name: `Flag: United States` →
/// `flag_united_states`.
pub fn snake(name: &str) -> String {
    name.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

/// Every emoji (skin tones too) by its Unicode name as a short name.
fn by_unicode_name() -> &'static HashMap<String, &'static str> {
    static NAMES: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = HashMap::new();
        for emoji in emojis::iter() {
            let tones = emoji.skin_tones().into_iter().flatten();
            for emoji in std::iter::once(emoji).chain(tones) {
                names.entry(snake(emoji.name())).or_insert(emoji.as_str());
            }
        }
        names
    })
}

/// The names GitHub's and Unicode's don't give: from a table of one emoji
/// per line, a tab, its names (space-separated; the first is the one to
/// send). Lines without a tab are comments (`#️⃣` starts with `#`).
pub struct Names<'a> {
    emoji: HashMap<&'a str, &'a str>,
    send: HashMap<&'a str, &'a str>,
}

impl<'a> Names<'a> {
    pub fn parse(table: &'a str) -> Self {
        let mut names = Names {
            emoji: HashMap::new(),
            send: HashMap::new(),
        };
        for line in table.lines() {
            let Some((emoji, list)) = line.split_once('\t') else {
                continue;
            };
            for (index, name) in list.split(' ').enumerate() {
                if index == 0 {
                    names.send.insert(emoji, name);
                }
                names.emoji.insert(name, emoji);
            }
        }
        names
    }

    /// The emoji a short name stands for: the table's, else GitHub's or
    /// Unicode's, else (`thumbsup_tone3`) one of those with a skin tone.
    pub fn emoji(&self, name: &str) -> Option<&'a str> {
        if let Some(emoji) = self.emoji.get(name) {
            return Some(emoji);
        }
        if let Some(emoji) = emojis::get_by_shortcode(name) {
            return Some(emoji.as_str());
        }
        if let Some(emoji) = by_unicode_name().get(name) {
            return Some(emoji);
        }
        let (base, tone) = SKIN_TONES.iter().enumerate().find_map(|(index, tone)| {
            let base = name.strip_suffix(&format!("_tone{}", index + 1))?;
            Some((base, *tone))
        })?;
        let base = emojis::get(self.emoji(base)?)?;
        Some(base.with_skin_tone(tone)?.as_str())
    }

    /// The name to send for an emoji: the table's first, else GitHub's,
    /// else Unicode's.
    pub fn name(&self, emoji: &'static emojis::Emoji) -> String {
        if let Some(name) = self.send.get(emoji.as_str()) {
            return (*name).to_owned();
        }
        emoji
            .shortcode()
            .map(str::to_owned)
            .unwrap_or_else(|| snake(emoji.name()))
    }
}

/// The app's table.
pub fn standard() -> &'static Names<'static> {
    static NAMES: OnceLock<Names<'static>> = OnceLock::new();
    NAMES.get_or_init(|| Names::parse(include_str!("../data/emoji-names.tsv")))
}

#[cfg(test)]
mod tests {
    use super::{snake, standard};

    #[test]
    fn names_both_ways() {
        let names = standard();
        assert_eq!(names.emoji("slight_smile"), Some("🙂"));
        assert_eq!(names.emoji("slightly_smiling_face"), Some("🙂"));
        assert_eq!(names.emoji("thumbsup_tone3"), Some("👍🏽"));
        assert_eq!(names.emoji("partyparrot"), None);
        assert_eq!(names.name(emojis::get("🙂").unwrap()), "slight_smile");
        assert_eq!(names.name(emojis::get("👍").unwrap()), "thumbsup");
    }

    #[test]
    fn snake_names() {
        assert_eq!(snake("Flag: United States"), "flag_united_states");
        assert_eq!(snake("smiling face"), "smiling_face");
    }
}
