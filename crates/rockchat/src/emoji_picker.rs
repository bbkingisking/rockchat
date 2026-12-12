//! The emoji picker, for reacting and for writing: the server's own emoji,
//! then every standard one by category, in a grid with a search field
//! above. Enter picks the first found; clicking picks any.

use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::emoji::CustomEmojis;
use crate::emoji_names;
use crate::formatting;

/// Emoji to a row, a cell's side, the emoji's size in it.
const COLUMNS: usize = 9;
const CELL: Pixels = px(36.);
const EMOJI_SIZE: Pixels = px(22.);
/// The grid's height: about nine rows.
const GRID_HEIGHT: Pixels = px(330.);

/// One emoji on offer.
#[derive(Clone)]
struct Entry {
    /// Its short name, as sent to the server: `thumbsup`, `partyparrot`.
    name: SharedString,
    /// A standard emoji's character(s); `None` for the server's own.
    text: Option<&'static str>,
    /// Lower-case words it's found by, its name among them.
    words: SharedString,
    category: &'static str,
}

/// The standard ones, in Unicode's order and groups (from the `emojis`
/// crate), none newer than the server knows ([`emoji_names::NEWEST`]); each
/// found by the name it's sent as, GitHub's names and its Unicode name.
fn standard() -> &'static [Entry] {
    static ENTRIES: OnceLock<Vec<Entry>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        let names = emoji_names::standard();
        let entries: Vec<Entry> = emojis::iter()
            .filter(|emoji| emoji.unicode_version() <= emoji_names::NEWEST)
            .map(|emoji| {
                let name = names.name(emoji);
                let mut words = vec![name.clone()];
                words.extend(emoji.shortcodes().filter(|s| *s != name).map(str::to_owned));
                words.push(emoji.name().to_lowercase());
                Entry {
                    name: name.into(),
                    text: Some(emoji.as_str()),
                    words: words.join(" ").into(),
                    category: category(emoji.group()),
                }
            })
            .collect();
        log::debug!("emoji picker: {} standard emoji", entries.len());
        entries
    })
}

/// A Unicode group's category: smileys and people together.
fn category(group: emojis::Group) -> &'static str {
    match group {
        emojis::Group::SmileysAndEmotion | emojis::Group::PeopleAndBody => "people",
        emojis::Group::AnimalsAndNature => "nature",
        emojis::Group::FoodAndDrink => "food",
        emojis::Group::TravelAndPlaces => "travel",
        emojis::Group::Activities => "activity",
        emojis::Group::Objects => "objects",
        emojis::Group::Symbols => "symbols",
        emojis::Group::Flags => "flags",
    }
}

/// A category's heading in the grid.
fn heading(category: &str) -> &'static str {
    match category {
        "custom" => "This server's",
        "people" => "Smileys & people",
        "nature" => "Animals & nature",
        "food" => "Food & drink",
        "activity" => "Activities",
        "travel" => "Travel & places",
        "objects" => "Objects",
        "symbols" => "Symbols",
        "flags" => "Flags",
        _ => "Other",
    }
}

/// A line of the grid: a category's heading, or up to [`COLUMNS`] emoji
/// (indexes into `found`). All the same height, so the list can skip to
/// any of them without drawing those above.
enum Row {
    Heading(&'static str),
    Emoji(Range<usize>),
}

/// Those whose words contain `query` (all, if it's empty), names that
/// start with it first. Pure, for testing.
fn search(entries: &[Entry], query: &str) -> Vec<Entry> {
    if query.is_empty() {
        return entries.to_vec();
    }
    let (mut first, rest): (Vec<Entry>, Vec<Entry>) = entries
        .iter()
        .filter(|entry| entry.words.contains(query))
        .cloned()
        .partition(|entry| entry.name.starts_with(query));
    first.extend(rest);
    first
}

/// Headings (only when not searching: found emoji read as one list) and
/// rows of emoji.
fn rows(found: &[Entry], headings: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut start = 0;
    while start < found.len() {
        let category = found[start].category;
        let end = if headings {
            found[start..]
                .iter()
                .position(|entry| entry.category != category)
                .map_or(found.len(), |n| start + n)
        } else {
            found.len()
        };
        if headings {
            rows.push(Row::Heading(heading(category)));
        }
        let mut at = start;
        while at < end {
            let to = (at + COLUMNS).min(end);
            rows.push(Row::Emoji(at..to));
            at = to;
        }
        start = end;
    }
    rows
}

/// The emoji picked: its short name, and a standard one's character(s)
/// (`None` for the server's own, which only have a name).
type OnPick = Rc<dyn Fn(SharedString, Option<&'static str>, &mut Window, &mut App)>;

pub struct EmojiPicker {
    search: Entity<InputState>,
    /// What's on offer: the server's own, then the standard ones.
    all: Vec<Entry>,
    found: Vec<Entry>,
    rows: Vec<Row>,
    searching: bool,
    emoji: Entity<CustomEmojis>,
    on_pick: OnPick,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EmojiPicker {
    /// `on_pick` gets the chosen emoji's short name, and a standard one's
    /// character(s).
    pub fn new(
        emoji: Entity<CustomEmojis>,
        on_pick: impl Fn(SharedString, Option<&'static str>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search emoji…"));
        let custom: Vec<Entry> = emoji
            .read(cx)
            .names()
            .into_iter()
            .map(|(name, aliases)| Entry {
                words: format!("{name} {}", aliases.join(" "))
                    .to_lowercase()
                    .into(),
                name: name.into(),
                text: None,
                category: "custom",
            })
            .collect();
        // Their pictures, for drawing them.
        emoji.update(cx, |emoji, cx| {
            emoji.want(custom.iter().map(|entry| entry.name.to_string()), cx)
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |this, search, event, window, cx| match event {
                    InputEvent::Change => {
                        let query = search.read(cx).value().trim().to_lowercase();
                        this.show(&query);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(entry) = this.found.first() {
                            log::debug!("emoji picker: Enter picks {}", entry.name);
                            let (pick, name, text) =
                                (this.on_pick.clone(), entry.name.clone(), entry.text);
                            // Not while this picker is busy: picking closes it.
                            window.defer(cx, move |window, cx| pick(name, text, window, cx));
                        }
                    }
                    _ => {}
                },
            ),
            // The server's pictures, as they come.
            cx.observe(&emoji, |_, _, cx| cx.notify()),
        ];
        let mut all = custom;
        all.extend_from_slice(standard());
        let mut picker = Self {
            search,
            all,
            found: Vec::new(),
            rows: Vec::new(),
            searching: false,
            emoji,
            on_pick: Rc::new(on_pick),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        picker.show("");
        picker
    }

    /// The search field's focus: it's focused on opening.
    pub fn search_focus(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }

    fn show(&mut self, query: &str) {
        self.found = search(&self.all, query);
        self.searching = !query.is_empty();
        self.rows = rows(&self.found, !self.searching);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        log::debug!("emoji picker: {query:?} finds {}", self.found.len());
    }

    fn cell(&self, index: usize, cx: &App) -> AnyElement {
        let entry = &self.found[index];
        let theme = cx.theme();
        let face = match entry.text {
            Some(text) => div().text_size(EMOJI_SIZE).child(text).into_any_element(),
            None => formatting::emoji_picture(
                format!("picker-{}", entry.name),
                self.emoji.read(cx).picture(&entry.name),
                rems(1.375),
            ),
        };
        let (on_pick, name, text) = (self.on_pick.clone(), entry.name.clone(), entry.text);
        let tip: SharedString = format!(":{}:", entry.name).into();
        div()
            .id(ElementId::Name(format!("pick-{}", entry.name).into()))
            .size(CELL)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            // What Enter picks, while searching.
            .when(self.searching && index == 0, |cell| {
                cell.bg(theme.secondary)
            })
            .hover(|cell| cell.bg(theme.secondary_hover))
            .child(face)
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_click(move |_, window, cx| {
                log::debug!("emoji picker: picked {name}");
                on_pick(name.clone(), text, window, cx)
            })
            .into_any_element()
    }
}

impl Render for EmojiPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let grid = if self.rows.is_empty() {
            div()
                .h(GRID_HEIGHT)
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("No emoji found")
                .into_any_element()
        } else {
            uniform_list(
                "emoji-picker",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .map(|index| match &this.rows[index] {
                            Row::Heading(text) => div()
                                .h(CELL)
                                .flex()
                                .items_end()
                                .pb_1()
                                .px_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().muted_foreground)
                                .child(*text)
                                .into_any_element(),
                            Row::Emoji(cells) => div()
                                .h(CELL)
                                .flex()
                                .children(cells.clone().map(|i| this.cell(i, cx)))
                                .into_any_element(),
                        })
                        .collect()
                }),
            )
            .track_scroll(&self.scroll)
            .h(GRID_HEIGHT)
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Input::new(&self.search).small().cleanable(true).prefix(
                    Icon::new(IconName::Search)
                        .small()
                        .text_color(theme.muted_foreground),
                ),
            )
            .child(grid)
    }
}

#[cfg(test)]
mod tests {
    use super::{COLUMNS, Row, rows, search, standard};

    #[test]
    fn the_table_reads() {
        let all = standard();
        assert!(all.len() > 1500);
        let thumbsup = all.iter().find(|e| e.name == "thumbsup").unwrap();
        assert_eq!(thumbsup.text, Some("👍"));
        assert_eq!(all[0].category, "people");
    }

    #[test]
    fn search_puts_names_that_start_with_it_first() {
        let found = search(standard(), "heart");
        assert!(found[0].name.starts_with("heart"));
        // Found by a keyword too, not only the name.
        assert!(
            search(standard(), "+1")
                .iter()
                .any(|e| e.name == "thumbsup")
        );
        assert!(search(standard(), "zzzzzz").is_empty());
    }

    #[test]
    fn rows_have_headings_and_wrap() {
        let all = standard();
        let rows = rows(all, true);
        assert!(matches!(rows[0], Row::Heading("Smileys & people")));
        assert!(matches!(&rows[1], Row::Emoji(r) if r.len() == COLUMNS));
        let headings = rows.iter().filter(|r| matches!(r, Row::Heading(_))).count();
        assert_eq!(headings, 8);
        // Searching: no headings.
        let found = search(all, "cat");
        assert!(
            !super::rows(&found, false)
                .iter()
                .any(|r| matches!(r, Row::Heading(_)))
        );
    }
}
