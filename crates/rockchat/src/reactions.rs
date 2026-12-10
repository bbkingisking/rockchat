//! Reactions under a message: a chip per emoji with how many reacted, yours
//! tinted and outlined. Hovering one says who; clicking it adds yours or
//! takes it back (see `RoomView::toggle_reaction`).
//!
//! The server names every reaction by its short name (`:thumbsup:`, or a
//! custom emoji's `:partyparrot:`), never by the emoji itself: ordinary ones
//! are drawn as their emoji, custom ones as their picture.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::assets::IconName;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::message::{Message, Reaction};

use crate::emoji::CustomEmojis;
use crate::formatting;
use crate::room_view::RoomView;

/// The emoji offered first, without opening the picker: in a message's
/// menu, and on the bar holding ⌥ Option shows. Short names, no colons.
pub const FAVOURITES: [&str; 6] = ["thumbsup", "heart", "joy", "tada", "open_mouth", "cry"];

/// Past this many reactions, only this many show (about two rows), with a
/// "+N" chip for the rest. The server sets no limit.
pub const SHOWN: usize = 16;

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

/// The favourites, side by side, yours among them tinted; `pick` is called
/// with the one clicked (or pressed on: see [`menu_favourites`]).
fn favourite_buttons(
    message: &Message,
    me: &str,
    id: &str,
    pick: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
    on_press: bool,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    div()
        .flex()
        .items_center()
        .gap_0p5()
        .children(FAVOURITES.map(|name| {
            let yours = message
                .reactions
                .iter()
                .any(|r| code(r) == name && r.by(me));
            let pick = pick.clone();
            let button = div()
                .id(ElementId::Name(
                    format!("{}-{id}-{name}", message.id).into(),
                ))
                .size(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .text_size(px(18.))
                .when(yours, |b| b.bg(theme.primary.opacity(0.16)))
                .hover(|b| b.bg(theme.secondary_hover))
                .child(formatting::standard_emoji(name).unwrap_or(name));
            if on_press {
                button.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    pick(name, window, cx)
                })
            } else {
                button.on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    pick(name, window, cx)
                })
            }
        }))
}

/// The favourites row at the top of a message's menu. The menu only says
/// its row was clicked, not where, so pressing an emoji notes which one in
/// `chosen` and the row's click (`on_click` of its menu item) acts on it.
pub fn menu_favourites(
    message: &Message,
    me: &str,
    chosen: Rc<Cell<Option<&'static str>>>,
    cx: &App,
) -> AnyElement {
    favourite_buttons(
        message,
        me,
        "menu",
        move |name, _, _| chosen.set(Some(name)),
        true,
        cx,
    )
    .py_1()
    .into_any_element()
}

/// The bar holding ⌥ Option shows by a message under the mouse: the
/// favourites and a + for the picker. Never there otherwise.
pub fn quick_bar(message: &Message, me: &str, view: WeakEntity<RoomView>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let message_id = message.id.clone();
    let toggle = {
        let (view, message_id) = (view.clone(), message_id.clone());
        move |name: &'static str, window: &mut Window, cx: &mut App| {
            let message_id = message_id.clone();
            _ = view.update(cx, |view, cx| {
                view.toggle_reaction(message_id, name.to_owned(), window, cx)
            });
        }
    };
    let more = div()
        .id(ElementId::Name(format!("{message_id}-quick-more").into()))
        .size(px(30.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(|b| b.bg(theme.secondary_hover))
        .child(
            Icon::new(IconName::Plus)
                .small()
                .text_color(theme.muted_foreground),
        )
        .tooltip(|window, cx| Tooltip::new("More reactions").build(window, cx))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let message_id = message_id.clone();
            _ = view.update(cx, |view, cx| view.pick_reaction(message_id, window, cx));
        });
    favourite_buttons(message, me, "quick", toggle, false, cx)
        .px_1()
        .py_0p5()
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .shadow_md()
        .child(more)
        .into_any_element()
}

/// The chips for a message's reactions, wrapping if there are many; `None`
/// if it has none. Laid out by the caller, under the bubble.
/// Which of `reactions` to show when there are too many: yours, then the
/// most reacted with, up to `limit`, in their own order. Indexes. Pure, for
/// testing.
pub fn shown(reactions: &[Reaction], me: &str, limit: usize) -> Vec<usize> {
    let mut ranked: Vec<usize> = (0..reactions.len()).collect();
    // Stable: equals keep the server's order.
    ranked.sort_by_key(|&i| {
        let reaction = &reactions[i];
        (
            !reaction.by(me),
            std::cmp::Reverse(reaction.usernames.len()),
        )
    });
    ranked.truncate(limit);
    ranked.sort_unstable();
    ranked
}

/// A chip of text, not an emoji: "+N", "Show fewer".
fn more_chip(id: String, label: String, tip: &'static str, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    div()
        .id(ElementId::Name(id.into()))
        .flex()
        .items_center()
        .h(CHIP_HEIGHT)
        .px_2()
        .rounded_full()
        .border_1()
        .border_color(transparent_black())
        .cursor_pointer()
        .bg(theme.secondary)
        .hover(|chip| chip.border_color(theme.border))
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(label)
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
}

pub fn chips(
    message: &Message,
    me: &str,
    names: &HashMap<String, String>,
    emoji: &CustomEmojis,
    // All shown, after "+N" was clicked.
    all: bool,
    view: WeakEntity<RoomView>,
    cx: &App,
) -> Option<AnyElement> {
    if message.reactions.is_empty() {
        return None;
    }
    let theme = cx.theme();
    let many = message.reactions.len() > SHOWN;
    let indexes: Vec<usize> = if many && !all {
        // One place kept for the "+N".
        shown(&message.reactions, me, SHOWN - 1)
    } else {
        (0..message.reactions.len()).collect()
    };
    let hidden = message.reactions.len() - indexes.len();
    let toggle = |show: bool| {
        let (view, message_id) = (view.clone(), message.id.clone());
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            let message_id = message_id.clone();
            _ = view.update(cx, |view, cx| view.show_all_reactions(message_id, show, cx));
        }
    };
    let more = (hidden > 0).then(|| {
        more_chip(
            format!("{}-reactions-more", message.id),
            format!("+{hidden}"),
            "Show all reactions",
            cx,
        )
        .on_click(toggle(true))
    });
    let fewer = (many && all).then(|| {
        more_chip(
            format!("{}-reactions-fewer", message.id),
            "Show fewer".into(),
            "Show the most used only",
            cx,
        )
        .on_click(toggle(false))
    });
    let chips = indexes.into_iter().map(|index| {
        let reaction = &message.reactions[index];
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
            .children(more)
            .children(fewer)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings GPUI's own `test` attribute along.
    use super::{HashMap, Message, Reaction, set, shown, who};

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
    fn shown_keeps_yours_and_the_most_used_in_order() {
        let reactions = vec![
            reaction(&["a"]),
            reaction(&["a", "b", "c"]),
            reaction(&["b"]),
            reaction(&["me"]),
            reaction(&["a", "b"]),
        ];
        // Yours (3), then the most used (1, 4), in their own order.
        assert_eq!(shown(&reactions, "me", 3), [1, 3, 4]);
        assert_eq!(shown(&reactions, "me", 10), [0, 1, 2, 3, 4]);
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
