//! Reactions under a message: a chip per emoji with how many reacted, yours
//! tinted and outlined. Hovering one says who; clicking it adds yours or
//! takes it back (see `RoomView::toggle_reaction`).
//!
//! The server names every reaction by its short name (`:thumbsup:`, or a
//! custom emoji's `:partyparrot:`), never by the emoji itself: ordinary ones
//! are drawn as their emoji, custom ones as their picture.

use std::collections::HashMap;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::message::{Message, Reaction};

use crate::emoji::CustomEmojis;
use crate::formatting;
use crate::room_view::RoomView;

/// A chip's height; its emoji's size.
const CHIP_HEIGHT: Pixels = px(24.);
const EMOJI_SIZE: Rems = rems(1.);

/// The short name inside a reaction's `:name:`.
pub fn code(reaction: &Reaction) -> &str {
    reaction.emoji.trim_matches(':')
}

/// The custom emoji among a message's reactions, for fetching their pictures.
pub fn custom_codes(message: &Message) -> impl Iterator<Item = String> + '_ {
    message
        .reactions
        .iter()
        .map(|reaction| code(reaction).to_owned())
        .filter(|code| formatting::standard_emoji(code).is_none())
}

/// Adds (`on`) or takes back `me`'s reaction `emoji` (`:name:`) in a copy
/// of a message held here, as the server will: shown at once, before it
/// says so. A new emoji goes last; one nobody's left on goes.
pub fn set(message: &mut Message, emoji: &str, me: &str, on: bool) {
    let at = message.reactions.iter().position(|r| r.emoji == emoji);
    match (at, on) {
        (Some(at), true) if !message.reactions[at].by(me) => {
            message.reactions[at].usernames.push(me.to_owned());
        }
        (None, true) => message.reactions.push(Reaction {
            emoji: emoji.to_owned(),
            usernames: vec![me.to_owned()],
            names: Vec::new(),
        }),
        (Some(at), false) => {
            let reaction = &mut message.reactions[at];
            if let Some(index) = reaction.usernames.iter().position(|u| u == me) {
                reaction.usernames.remove(index);
                // The names go with the usernames, when the server sent them.
                if index < reaction.names.len() {
                    reaction.names.remove(index);
                }
            }
            if reaction.usernames.is_empty() {
                message.reactions.remove(at);
            }
        }
        _ => {}
    }
}

/// "Ana, Ben and you reacted with :tada:". `names` gives display names for
/// usernames; anyone not in it shows as @username.
pub fn who(reaction: &Reaction, me: &str, names: &HashMap<String, String>) -> String {
    let mut people: Vec<String> = reaction
        .usernames
        .iter()
        .enumerate()
        .filter(|(_, username)| *username != me)
        .map(|(index, username)| {
            // The server's own display names, when it sends them.
            reaction
                .names
                .get(index)
                .filter(|name| !name.is_empty())
                .or_else(|| names.get(username))
                .cloned()
                .unwrap_or_else(|| format!("@{username}"))
        })
        .collect();
    if reaction.by(me) {
        people.push("you".to_owned());
    }
    let people = match people.as_slice() {
        [] => "Nobody".to_owned(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let people = capitalized(people);
    format!("{people} reacted with {}", reaction.emoji)
}

fn capitalized(text: String) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    }
}

/// The chips for a message's reactions, wrapping if there are many; `None`
/// if it has none. Laid out by the caller, under the bubble.
pub fn chips(
    message: &Message,
    me: &str,
    names: &HashMap<String, String>,
    emoji: &CustomEmojis,
    view: WeakEntity<RoomView>,
    cx: &App,
) -> Option<AnyElement> {
    if message.reactions.is_empty() {
        return None;
    }
    let theme = cx.theme();
    let chips = message.reactions.iter().map(|reaction| {
        let mine = reaction.by(me);
        let code = code(reaction).to_owned();
        let id = format!("{}-reaction-{code}", message.id);
        let face = match formatting::standard_emoji(&code) {
            Some(text) => div().text_size(EMOJI_SIZE).child(text).into_any_element(),
            None if emoji.is_custom(&code) => {
                formatting::emoji_picture(format!("{id}-picture"), emoji.picture(&code), EMOJI_SIZE)
            }
            // Gone from the server, or never there: its name, as it is.
            None => div()
                .text_xs()
                .child(reaction.emoji.clone())
                .into_any_element(),
        };
        let tip = who(reaction, me, names);
        let (message_id, view) = (message.id.clone(), view.clone());
        div()
            .id(ElementId::Name(id.into()))
            .flex()
            .items_center()
            .gap_1()
            .h(CHIP_HEIGHT)
            .px_2()
            .rounded_full()
            .border_1()
            .cursor_pointer()
            .map(|chip| {
                if mine {
                    chip.bg(theme.primary.opacity(0.16))
                        .border_color(theme.primary)
                } else {
                    chip.bg(theme.secondary)
                        .border_color(transparent_black())
                        .hover(|chip| chip.border_color(theme.border))
                }
            })
            .child(face)
            .child(
                div()
                    .text_xs()
                    .text_color(if mine {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    })
                    .child(reaction.usernames.len().to_string()),
            )
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_click(move |_, window, cx| {
                // Not the bubble's own click (e.g. vim mode's cursor).
                cx.stop_propagation();
                let (message_id, emoji) = (message_id.clone(), code.clone());
                _ = view.update(cx, |view, cx| {
                    view.toggle_reaction(message_id, emoji, window, cx)
                });
            })
    });
    Some(
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(chips)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings GPUI's own `test` attribute along.
    use super::{HashMap, Message, Reaction, set, who};

    fn reaction(usernames: &[&str]) -> Reaction {
        Reaction {
            emoji: ":tada:".into(),
            usernames: usernames.iter().map(|u| u.to_string()).collect(),
            names: Vec::new(),
        }
    }

    #[test]
    fn who_names_people_you_last() {
        let names = HashMap::from([("ana".to_owned(), "Ana Lee".to_owned())]);
        assert_eq!(
            who(&reaction(&["me", "ana", "ben"]), "me", &names),
            "Ana Lee, @ben and you reacted with :tada:"
        );
        assert_eq!(
            who(&reaction(&["me"]), "me", &names),
            "You reacted with :tada:"
        );
        assert_eq!(
            who(&reaction(&["ana"]), "me", &names),
            "Ana Lee reacted with :tada:"
        );
    }

    fn message(reactions: Vec<Reaction>) -> Message {
        let mut message: Message = serde_json::from_value(serde_json::json!({
            "_id": "m", "rid": "r", "ts": "2024-01-01T00:00:00Z",
            "u": {"_id": "u", "username": "ana"}
        }))
        .unwrap();
        message.reactions = reactions;
        message
    }

    #[test]
    fn set_adds_and_takes_back() {
        let mut m = message(vec![reaction(&["ana"])]);
        set(&mut m, ":tada:", "me", true);
        assert_eq!(m.reactions[0].usernames, ["ana", "me"]);
        // Twice changes nothing.
        set(&mut m, ":tada:", "me", true);
        assert_eq!(m.reactions[0].usernames.len(), 2);
        set(&mut m, ":heart:", "me", true);
        assert_eq!(m.reactions[1].emoji, ":heart:");
        set(&mut m, ":heart:", "me", false);
        set(&mut m, ":tada:", "me", false);
        assert_eq!(m.reactions.len(), 1);
        assert_eq!(m.reactions[0].usernames, ["ana"]);
        // Taking back what isn't there changes nothing.
        set(&mut m, ":fire:", "me", false);
        assert_eq!(m.reactions.len(), 1);
    }

    #[test]
    fn the_servers_names_come_first() {
        let mut with_names = reaction(&["ana"]);
        with_names.names = vec!["Ana from the server".into()];
        let names = HashMap::from([("ana".to_owned(), "Ana Lee".to_owned())]);
        assert_eq!(
            who(&with_names, "me", &names),
            "Ana from the server reacted with :tada:"
        );
    }
}
