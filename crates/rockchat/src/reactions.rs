//! Reactions under a message: a chip per emoji with how many reacted, yours
//! tinted and outlined. Hovering one says who; clicking it adds yours or
//! takes it back (see `RoomView::toggle_reaction`).
//!
//! The server names every reaction by its short name (`:thumbsup:`, or a
//! custom emoji's `:partyparrot:`), never by the emoji itself: ordinary ones
//! are drawn as their emoji, custom ones as their picture.

use std::collections::HashMap;
use std::ops::Range;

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

/// The emoji offered first, without opening the picker: on the bar holding
/// ⌥ Option shows. Short names, no colons.
pub const FAVOURITES: [&str; 6] = ["thumbsup", "heart", "joy", "tada", "open_mouth", "cry"];

/// Past this many reactions, only the most used show (about two rows), with
/// a "+N" chip that opens them all. The server sets no limit.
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
    format!(
        "{} reacted with {}",
        people(reaction, me, names),
        reaction.emoji
    )
}

/// "Ana, Ben and you": who reacted, you last.
pub fn people(reaction: &Reaction, me: &str, names: &HashMap<String, String>) -> String {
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
    capitalized(people)
}

fn capitalized(text: String) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    }
}

/// The favourites, side by side, yours among them tinted; `pick` is called
/// with the one clicked.
fn favourite_buttons(
    message: &Message,
    me: &str,
    id: &str,
    pick: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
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
            div()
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
                .child(formatting::standard_emoji(name).unwrap_or(name))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    pick(name, window, cx)
                })
        }))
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
    favourite_buttons(message, me, "quick", toggle, cx)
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

/// `reactions`' indexes, most reacted with first; equals keep the server's
/// order. Pure, for testing.
pub fn by_count(reactions: &[Reaction]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..reactions.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(reactions[i].usernames.len()));
    order
}

/// A reaction's emoji: a standard one as its character, a custom one as
/// its picture, one the server doesn't know (anymore) as `:name:`.
fn face(reaction: &Reaction, id: &str, size: Rems, emoji: &CustomEmojis) -> AnyElement {
    let code = code(reaction);
    match formatting::standard_emoji(code) {
        Some(text) => div().text_size(size).child(text).into_any_element(),
        None if emoji.is_custom(code) => {
            formatting::emoji_picture(format!("{id}-picture"), emoji.picture(code), size)
        }
        None => div()
            .text_xs()
            .child(reaction.emoji.clone())
            .into_any_element(),
    }
}

/// The chips for a message's reactions, most used first, wrapping if
/// there are many; `None` if it has none. Past [`SHOWN`], a "+N" chip
/// opens them all in a dialog (see [`AllReactions`]): the server sets no
/// limit, and thousands of chips are too many to draw. Laid out by the
/// caller, under the bubble; under yours (`right`), every row, wrapped or
/// not, keeps to the right edge, like the bubble.
pub fn chips(
    message: &Message,
    right: bool,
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
    let mut order = by_count(&message.reactions);
    let hidden = if order.len() > SHOWN {
        // One place kept for the "+N".
        order.truncate(SHOWN - 1);
        message.reactions.len() - order.len()
    } else {
        0
    };
    let more = (hidden > 0).then(|| {
        let (view, message_id) = (view.clone(), message.id.clone());
        div()
            .id(ElementId::Name(
                format!("{}-reactions-more", message.id).into(),
            ))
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
            .child(format!("+{hidden}"))
            .tooltip(|window, cx| Tooltip::new("All reactions").build(window, cx))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let message_id = message_id.clone();
                _ = view.update(cx, |view, cx| {
                    view.open_all_reactions(message_id, window, cx)
                });
            })
    });
    let chips = order.into_iter().map(|index| {
        let reaction = &message.reactions[index];
        let mine = reaction.by(me);
        let code = code(reaction).to_owned();
        let id = format!("{}-reaction-{code}", message.id);
        let face = face(reaction, &id, EMOJI_SIZE, emoji);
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
            .when(right, |chips| chips.justify_end())
            .gap_1()
            .children(chips)
            .children(more)
            .into_any_element(),
    )
}

/// A row of the all-reactions dialog: the emoji, how many, and who.
const ROW_HEIGHT: Pixels = px(40.);
/// The dialog's list: about nine rows.
const LIST_HEIGHT: Pixels = px(360.);

/// The dialog "+N" opens: every reaction of a message, one row each, most
/// used first, with who reacted; clicking one adds yours or takes it back.
/// The list draws only the rows in view, however many there are. It
/// follows the message as reactions come and go.
pub struct AllReactions {
    message_id: String,
    view: WeakEntity<RoomView>,
    emoji: Entity<CustomEmojis>,
    scroll: UniformListScrollHandle,
    _changes: Vec<Subscription>,
}

impl AllReactions {
    pub fn new(
        message_id: String,
        view: &Entity<RoomView>,
        emoji: Entity<CustomEmojis>,
        cx: &mut Context<Self>,
    ) -> Self {
        let changes = vec![
            cx.observe(view, |_, _, cx| cx.notify()),
            cx.observe(&emoji, |_, _, cx| cx.notify()),
        ];
        Self {
            message_id,
            view: view.downgrade(),
            emoji,
            scroll: UniformListScrollHandle::new(),
            _changes: changes,
        }
    }
}

impl Render for AllReactions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = self.view.upgrade() else {
            return div().into_any_element();
        };
        let count = view
            .read(cx)
            .message(&self.message_id)
            .map_or(0, |message| message.reactions.len());
        uniform_list(
            "all-reactions",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let Some(view) = this.view.upgrade() else {
                    return Vec::new();
                };
                let view_ref = view.read(cx);
                let Some(message) = view_ref.message(&this.message_id) else {
                    return Vec::new();
                };
                let (me, names) = (view_ref.my_username(), view_ref.people_names(cx));
                let order = by_count(&message.reactions);
                let emoji = this.emoji.read(cx);
                let theme = cx.theme();
                range
                    .filter_map(|at| order.get(at).map(|&i| &message.reactions[i]))
                    .map(|reaction| {
                        let mine = reaction.by(me);
                        let code = code(reaction).to_owned();
                        let id = format!("all-{}-{code}", this.message_id);
                        let (view, message_id) = (this.view.clone(), this.message_id.clone());
                        div()
                            .id(ElementId::Name(id.clone().into()))
                            .h(ROW_HEIGHT)
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_2()
                            .rounded_md()
                            .cursor_pointer()
                            .when(mine, |row| row.bg(theme.primary.opacity(0.12)))
                            .hover(|row| row.bg(theme.secondary_hover))
                            .child(
                                div()
                                    .w(px(28.))
                                    .flex_none()
                                    .flex()
                                    .justify_center()
                                    .child(face(reaction, &id, rems(1.375), emoji)),
                            )
                            .child(
                                div()
                                    .w(px(28.))
                                    .flex_none()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if mine {
                                        theme.primary
                                    } else {
                                        theme.foreground
                                    })
                                    .child(reaction.usernames.len().to_string()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(people(reaction, me, &names)),
                            )
                            .on_click(move |_, window, cx| {
                                let (message_id, emoji) = (message_id.clone(), code.clone());
                                _ = view.update(cx, |view, cx| {
                                    view.toggle_reaction(message_id, emoji, window, cx)
                                });
                            })
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .h(LIST_HEIGHT)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {

    /// Each favourite is the name the picker sends for its emoji, so it
    /// lands on the same reaction as one picked there.
    #[test]
    fn favourites_are_what_the_picker_sends() {
        let names = crate::emoji_names::standard();
        for name in super::FAVOURITES {
            let emoji = names.emoji(name).and_then(emojis::get).unwrap();
            assert_eq!(names.name(emoji), name);
        }
    }
    // Not `super::*`: that brings GPUI's own `test` attribute along.
    use super::{HashMap, Message, Reaction, by_count, set, who};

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
    fn most_used_first_whoever_it_is() {
        let reactions = vec![
            reaction(&["a"]),
            reaction(&["a", "b", "c"]),
            reaction(&["me"]),
            reaction(&["a", "b"]),
        ];
        // Equals (0 and 2) keep the server's order.
        assert_eq!(by_count(&reactions), [1, 3, 0, 2]);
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
