//! Makes `data/emoji-names.tsv`: the Rocket.Chat (JoyPixels) emoji names that
//! the app's own rules (`src/emoji_names.rs`: GitHub's names, Unicode's, a
//! `_toneN` suffix) don't already give, and, for every emoji the picker
//! offers, its main name when the rules would send another. Reads JoyPixels'
//! list of emoji, Emoji Toolkit's `emoji.json`:
//!
//!     curl -LO https://raw.githubusercontent.com/joypixels/emoji-toolkit/master/emoji.json
//!     cargo run --example emoji-names -- emoji.json > crates/rockchat/data/emoji-names.tsv
//!
//! Checks the table it makes, telling on stderr what it couldn't place.

#[path = "../src/emoji_names.rs"]
#[allow(dead_code)]
mod emoji_names;

use std::collections::HashMap;

use emoji_names::Names;

/// An emoji as the `emojis` crate writes it (JoyPixels' may differ in
/// variation selectors), or as it is if `emojis` hasn't it.
fn normalize(text: &str) -> String {
    let bare = |text: &str| -> String { text.chars().filter(|c| *c != '\u{fe0f}').collect() };
    [text.to_owned(), format!("{text}\u{fe0f}"), bare(text)]
        .into_iter()
        .filter_map(|text| emojis::get(&text))
        .find(|emoji| bare(emoji.as_str()) == bare(text))
        .map_or_else(|| text.to_owned(), |emoji| emoji.as_str().to_owned())
}

/// A table's text, the emoji in `emojis`' order (skin tones after theirs),
/// then any it doesn't know.
fn write(table: &HashMap<String, Vec<String>>) -> String {
    let mut text = String::from(
        "# Rocket.Chat's emoji names (JoyPixels' short names) that GitHub's and\n\
         # Unicode's don't give; see src/emoji_names.rs. Made by\n\
         # examples/emoji-names.rs. One emoji per line, a tab, its names\n\
         # (space-separated; the first is the one to send).\n",
    );
    let mut order: Vec<&str> = Vec::new();
    for emoji in emojis::iter() {
        order.push(emoji.as_str());
        order.extend(
            emoji
                .skin_tones()
                .into_iter()
                .flatten()
                .skip(1)
                .map(|e| e.as_str()),
        );
    }
    let known: std::collections::HashSet<&str> = order.iter().copied().collect();
    let mut rest: Vec<&str> = table
        .keys()
        .map(String::as_str)
        .filter(|emoji| !known.contains(emoji))
        .collect();
    rest.sort_unstable();
    order.extend(rest);
    for emoji in order {
        if let Some(names) = table.get(emoji) {
            text.push_str(&format!("{emoji}\t{}\n", names.join(" ")));
        }
    }
    text
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: emoji-names EMOJI_JSON");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("reading it")).expect("JSON");

    // Every name, with its emoji; and each emoji's main name.
    let mut all: Vec<(String, String)> = Vec::new();
    let mut main: HashMap<String, String> = HashMap::new();
    for entry in json.as_object().expect("an object").values() {
        let points = entry["code_points"]["fully_qualified"]
            .as_str()
            .unwrap_or_default();
        let emoji: String = points
            .split('-')
            .filter_map(|hex| char::from_u32(u32::from_str_radix(hex, 16).ok()?))
            .collect();
        let emoji = normalize(&emoji);
        let shortname = entry["shortname"]
            .as_str()
            .unwrap_or_default()
            .trim_matches(':');
        main.entry(emoji.clone())
            .or_insert_with(|| shortname.to_owned());
        let alternates = entry["shortname_alternates"]
            .as_array()
            .into_iter()
            .flatten();
        for name in std::iter::once(shortname).chain(
            alternates
                .filter_map(|name| name.as_str())
                .map(|n| n.trim_matches(':')),
        ) {
            all.push((name.to_owned(), emoji.clone()));
        }
    }
    // A name JoyPixels gives two emoji: its first, as before.
    let mut seen = std::collections::HashSet::new();
    all.retain(|(name, _)| seen.insert(name.clone()));
    // Plain names before toned ones: those may then come from their base.
    let toned = |name: &str| (1..=5).any(|n| name.ends_with(&format!("_tone{n}")));
    all.sort_by_key(|(name, _)| toned(name));

    let mut table: HashMap<String, Vec<String>> = HashMap::new();
    for (name, emoji) in &all {
        let text = write(&table);
        if Names::parse(&text).emoji(name) != Some(emoji.as_str()) {
            table.entry(emoji.clone()).or_default().push(name.clone());
        }
    }
    // What the picker sends: the main name, first on its emoji's line.
    let picker = emojis::iter().filter(|e| e.unicode_version() <= emoji_names::NEWEST);
    let text = write(&table);
    let names = Names::parse(&text);
    for emoji in picker.clone() {
        let Some(want) = main.get(emoji.as_str()) else {
            eprintln!("JoyPixels hasn't {} ({})", emoji.as_str(), emoji.name());
            continue;
        };
        let has_line = table.contains_key(emoji.as_str());
        if has_line || names.name(emoji) != *want {
            let line = table.entry(emoji.as_str().to_owned()).or_default();
            line.retain(|name| name != want);
            line.insert(0, want.clone());
        }
    }
    // Every line starts with its emoji's main name.
    for (emoji, line) in table.iter_mut() {
        if let Some(want) = main.get(emoji) {
            line.retain(|name| name != want);
            line.insert(0, want.clone());
        }
    }

    let text = write(&table);
    let names = Names::parse(&text);
    let wrong: Vec<_> = all
        .iter()
        .filter(|(name, emoji)| names.emoji(name) != Some(emoji.as_str()))
        .collect();
    let sent_wrong: Vec<_> = picker
        .filter(|e| {
            main.get(e.as_str())
                .is_some_and(|want| names.name(e) != *want)
        })
        .collect();
    eprintln!(
        "{} names, {} emoji; {} on {} lines here; wrong: {} read, {} sent",
        all.len(),
        main.len(),
        table.values().map(Vec::len).sum::<usize>(),
        table.len(),
        wrong.len(),
        sent_wrong.len(),
    );
    for (name, emoji) in wrong.iter().take(20) {
        eprintln!("  reads {name} as {:?}, not {emoji}", names.emoji(name));
    }
    print!("{text}");
}
