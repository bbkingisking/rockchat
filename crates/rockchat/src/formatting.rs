//! A message's formatting, drawn: the server's parsed tree
//! (`rocketchat_api::markup`) as GPUI elements. Paragraphs are styled text
//! with clickable links; blocks (lists, quotes, code) are boxes around them.
//!
//! Each paragraph is first flattened into one string plus styled stretches
//! ([`flatten`]), which is plain data and tested on its own.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::{ActiveTheme, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::markup::{Block, Emoji, Inline, LinkPreview};

use crate::emoji::CustomEmojis;
use crate::find;
use crate::settings::Settings;

/// Stands in for a custom emoji in a flattened paragraph's text.
const PLACEHOLDER: char = '\u{FFFC}';

/// A custom emoji's picture: still, and moving if it does.
#[derive(Clone)]
pub struct EmojiPicture {
    pub still: Arc<Image>,
    pub animated: Option<Arc<Image>>,
}

/// Colours for one bubble (mine and theirs differ), the code font, and the
/// custom emoji.
#[derive(Clone)]
pub struct Look<'a> {
    pub muted: Hsla,
    pub link: Hsla,
    pub mention: Hsla,
    pub code_background: Hsla,
    /// Inline `code`: no box, the code font in a colour of its own.
    pub code_text: Hsla,
    pub code_font: SharedString,
    /// A code block's title bar (on top of `code_background`), and the line
    /// under it.
    pub code_bar: Hsla,
    pub code_rule: Hsla,
    pub emoji: &'a CustomEmojis,
    /// The find bar's pattern, while it's open: its matches are marked.
    pub find: Option<&'a fancy_regex::Regex>,
    /// What a match looks like: a tint behind it.
    pub found: HighlightStyle,
}

impl<'a> Look<'a> {
    pub fn new(text: Hsla, mine: bool, emoji: &'a CustomEmojis, cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            emoji,
            find: None,
            // The theme's accent, faint, so the text reads on both bubbles.
            found: HighlightStyle {
                background_color: Some(theme.primary.opacity(0.4)),
                ..Default::default()
            },
            muted: if mine {
                text.opacity(0.7)
            } else {
                theme.muted_foreground
            },
            // On my (coloured) bubbles the theme's link colour would vanish:
            // links there are the text's colour, underlined.
            link: if mine { text } else { theme.link },
            mention: if mine { text } else { theme.link },
            code_background: text.opacity(0.12),
            // The colour code blocks give numbers, picked to read on both
            // bubbles (see `theme.rs`).
            code_text: theme
                .highlight_theme
                .style("number")
                .and_then(|style| style.color)
                .unwrap_or(text),
            code_font: theme.mono_font_family.clone(),
            code_bar: text.opacity(0.08),
            code_rule: text.opacity(0.12),
        }
    }

    /// With the find bar's pattern, if it's open.
    pub fn finding(mut self, find: Option<&'a fancy_regex::Regex>) -> Self {
        self.find = find;
        self
    }

    /// Where the find bar's pattern matches in `text`, if it's open.
    fn marks(&self, text: &str) -> Vec<Range<usize>> {
        self.find
            .map(|pattern| find::matches(pattern, text))
            .unwrap_or_default()
    }
}

/// Where a click on a link or mention goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Url(String),
    /// A person, by username: their DM.
    Person(String),
    /// A channel or group, by name.
    Room(String),
}

/// Follows a click: a URL in the browser, a mention in the app.
fn follow(target: &Target, window: &mut Window, cx: &mut App) {
    match target {
        Target::Url(url) => {
            log::debug!("opening a link from a message");
            cx.open_url(url);
        }
        mention => {
            log::debug!("mention clicked: {mention:?}");
            crate::workspace::open_mention(mention.clone(), window, cx);
        }
    }
}

/// A paragraph, flattened: its text, styled stretches and links.
#[derive(Debug, Default, PartialEq)]
pub struct Flat {
    pub text: String,
    pub styles: Vec<(Range<usize>, Style)>,
    /// Each link's (and mention's) stretch and where it goes.
    pub links: Vec<(Range<usize>, Target)>,
    /// Short codes not in the usual table (likely the server's own), each
    /// a `PLACEHOLDER` in the text.
    pub emoji: Vec<(Range<usize>, String)>,
}

/// How a stretch of text looks, before colours are known.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
    pub mention: bool,
    pub hidden: bool,
}

/// Flattens a paragraph. Links with a blank label (the ones Rocket.Chat
/// puts before quotes) are left out, with the space after them.
pub fn flatten(content: &[Inline]) -> Flat {
    let mut flat = Flat::default();
    push_all(&mut flat, content, Style::default());
    // What a left-out quote link leaves behind.
    let leading = flat.text.len() - flat.text.trim_start().len();
    if leading > 0 {
        flat.text.drain(..leading);
        let shift = |range: &mut Range<usize>| {
            range.start = range.start.saturating_sub(leading);
            range.end = range.end.saturating_sub(leading);
        };
        flat.styles.iter_mut().for_each(|(range, _)| shift(range));
        flat.links.iter_mut().for_each(|(range, _)| shift(range));
        flat.emoji.iter_mut().for_each(|(range, _)| shift(range));
        flat.styles.retain(|(range, _)| !range.is_empty());
        flat.links.retain(|(range, _)| !range.is_empty());
    }
    flat
}

fn push_all(flat: &mut Flat, content: &[Inline], style: Style) {
    for inline in content {
        push(flat, inline, style);
    }
}

fn push_text(flat: &mut Flat, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    let start = flat.text.len();
    flat.text.push_str(text);
    if style != Style::default() {
        flat.styles.push((start..flat.text.len(), style));
    }
}

fn push(flat: &mut Flat, inline: &Inline, style: Style) {
    match inline {
        Inline::Text(text) => push_text(flat, text, style),
        Inline::Bold(inner) => push_all(
            flat,
            inner,
            Style {
                bold: true,
                ..style
            },
        ),
        Inline::Italic(inner) => push_all(
            flat,
            inner,
            Style {
                italic: true,
                ..style
            },
        ),
        Inline::Strike(inner) => push_all(
            flat,
            inner,
            Style {
                strike: true,
                ..style
            },
        ),
        Inline::Spoiler(inner) => push_all(
            flat,
            inner,
            Style {
                hidden: true,
                ..style
            },
        ),
        Inline::Code(code) | Inline::Math(code) => push_text(
            flat,
            code,
            Style {
                code: true,
                ..style
            },
        ),
        Inline::Link { url, label } | Inline::Image { url, label } => {
            let mut inner = Flat::default();
            push_all(&mut inner, label, Style::default());
            if inner.text.trim().is_empty() {
                return;
            }
            let start = flat.text.len();
            push_all(
                flat,
                label,
                Style {
                    link: true,
                    ..style
                },
            );
            flat.links
                .push((start..flat.text.len(), Target::Url(url.clone())));
        }
        Inline::MentionUser(name) => {
            let start = flat.text.len();
            push_text(
                flat,
                &format!("@{name}"),
                Style {
                    mention: true,
                    ..style
                },
            );
            // @all and @here name everyone in the room: nowhere to go.
            if !matches!(name.as_str(), "all" | "here") {
                flat.links
                    .push((start..flat.text.len(), Target::Person(name.clone())));
            }
        }
        Inline::MentionChannel(name) => {
            let start = flat.text.len();
            push_text(
                flat,
                &format!("#{name}"),
                Style {
                    mention: true,
                    ..style
                },
            );
            flat.links
                .push((start..flat.text.len(), Target::Room(name.clone())));
        }
        Inline::Emoji(Emoji::ShortCode(code)) if standard_emoji(code).is_none() => {
            let start = flat.text.len();
            flat.text.push(PLACEHOLDER);
            flat.emoji.push((start..flat.text.len(), code.clone()));
        }
        Inline::Emoji(emoji) => push_text(flat, &emoji_text(emoji), style),
        Inline::Unknown(_) => {}
    }
}

/// An emoji as text: Unicode ones as they are, standard short codes as
/// their emoji (`smile` → 😄), and others (the server's own) as `:name:`.
pub fn emoji_text(emoji: &Emoji) -> String {
    match emoji {
        Emoji::Unicode(text) => text.clone(),
        Emoji::ShortCode(code) => standard_emoji(code)
            .map(str::to_owned)
            .unwrap_or_else(|| format!(":{code}:")),
    }
}

/// The emoji a standard short code stands for. Rocket.Chat's picker writes
/// JoyPixels' names (`slight_smile`); others write GitHub's
/// (`slightly_smiling_face`). Both are known; anything else is the server's own.
pub fn standard_emoji(code: &str) -> Option<&'static str> {
    if let Some(emoji) = emojis::get_by_shortcode(code) {
        return Some(emoji.as_str());
    }
    static JOYPIXELS: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    JOYPIXELS
        .get_or_init(|| {
            include_str!("../data/joypixels-shortcodes.tsv")
                .lines()
                .filter(|line| !line.starts_with('#'))
                .filter_map(|line| line.split_once('\t'))
                .collect()
        })
        .get(code)
        .copied()
}

fn highlight(style: Style, look: &Look) -> HighlightStyle {
    let mut highlight = HighlightStyle::default();
    if style.bold || style.mention {
        highlight.font_weight = Some(FontWeight::SEMIBOLD);
    }
    if style.italic {
        highlight.font_style = Some(FontStyle::Italic);
    }
    if style.strike {
        highlight.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.),
            color: None,
        });
    }
    if style.code {
        // Its font is changed apart: see `code_fonts`.
        highlight.color = Some(look.code_text);
    }
    if style.mention {
        highlight.color = Some(look.mention);
    }
    if style.link {
        highlight.color = Some(look.link);
        highlight.underline = Some(UnderlineStyle {
            thickness: px(1.),
            color: None,
            wavy: false,
        });
    }
    if style.hidden {
        highlight.color = Some(look.muted);
        highlight.background_color = Some(look.muted);
    }
    highlight
}

/// The code font for the inline code among `styles`, within `range` and
/// counted from its start. GPUI's highlights can't change the font; this
/// does, on top of the size and style the text has where it's shown.
fn code_fonts(
    styles: &[(Range<usize>, Style)],
    range: Range<usize>,
    look: &Look,
) -> Vec<(Range<usize>, SharedString)> {
    styles
        .iter()
        .filter(|(_, style)| style.code)
        .filter_map(|(styled, _)| {
            let start = styled.start.max(range.start);
            let end = styled.end.min(range.end);
            (start < end).then(|| {
                (
                    start - range.start..end - range.start,
                    look.code_font.clone(),
                )
            })
        })
        .collect()
}

/// A paragraph as text, links opening in the browser. `note` is added at
/// the end in grey: "(edited)".
fn paragraph(id: ElementId, flat: Flat, note: Option<&str>, look: &Look) -> AnyElement {
    if !flat.emoji.is_empty() {
        return paragraph_with_emoji(id, flat, note, look);
    }
    let Flat {
        mut text,
        styles,
        links,
        ..
    } = flat;
    let fonts = code_fonts(&styles, 0..text.len(), look);
    let highlights: Vec<_> = styles
        .into_iter()
        .map(|(range, style)| (range, highlight(style, look)))
        .collect();
    let mut highlights = find::mark(highlights, &look.marks(&text), look.found);
    if let Some(note) = note {
        let start = text.len() + 1;
        text.push(' ');
        text.push_str(note);
        highlights.push((
            start..text.len(),
            HighlightStyle {
                color: Some(look.muted),
                ..Default::default()
            },
        ));
    }
    let styled = StyledText::new(text)
        .with_highlights(highlights)
        .with_font_family_overrides(fonts);
    if links.is_empty() {
        return styled.into_any_element();
    }
    let (ranges, targets): (Vec<_>, Vec<_>) = links.into_iter().unzip();
    InteractiveText::new(id, styled)
        .on_click(ranges, move |index, window, cx| {
            if let Some(target) = targets.get(index) {
                follow(target, window, cx);
            }
        })
        .into_any_element()
}

/// A paragraph with custom emoji in it. Text can't hold pictures, so it's
/// laid out word by word (each its own bit of styled text) with the
/// pictures between, wrapping like text.
fn paragraph_with_emoji(id: ElementId, flat: Flat, note: Option<&str>, look: &Look) -> AnyElement {
    let mut pieces: Vec<AnyElement> = Vec::new();
    let mut start = 0;
    let text = flat.text.as_str();
    // Found in the whole text, so a match can run across words.
    let marks = look.marks(text);
    // The words from `start` to `end`, as one piece.
    let cut = |start: &mut usize, end: usize, pieces: &mut Vec<AnyElement>| {
        if end > *start {
            pieces.push(word(&id, pieces.len(), *start..end, &flat, &marks, look));
        }
        *start = end;
    };
    for (index, c) in text.char_indices() {
        if index < start {
            continue;
        }
        if let Some((range, code)) = flat.emoji.iter().find(|(range, _)| range.start == index) {
            cut(&mut start, index, &mut pieces);
            pieces.push(if look.emoji.is_custom(code) {
                emoji_picture(
                    format!("{id:?}-e{index}"),
                    look.emoji.picture(code),
                    rems(1.375),
                )
            } else {
                div().child(format!(":{code}:")).into_any_element()
            });
            start = range.end;
        } else if c.is_whitespace() {
            // The space stays with the word before it.
            cut(&mut start, index + c.len_utf8(), &mut pieces);
        }
    }
    cut(&mut start, text.len(), &mut pieces);
    if let Some(note) = note {
        pieces.push(
            div()
                .pl_1()
                .text_color(look.muted)
                .child(note.to_owned())
                .into_any_element(),
        );
    }
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .children(pieces)
        .into_any_element()
}

/// One word of a paragraph, with its styles and the find bar's `marks`
/// (in the whole paragraph), clickable if it's in a link.
fn word(
    id: &ElementId,
    index: usize,
    range: Range<usize>,
    flat: &Flat,
    marks: &[Range<usize>],
    look: &Look,
) -> AnyElement {
    let text = flat.text[range.clone()].to_owned();
    let highlights: Vec<_> = flat
        .styles
        .iter()
        .filter_map(|(styled, style)| {
            let start = styled.start.max(range.start);
            let end = styled.end.min(range.end);
            (start < end).then(|| {
                (
                    start - range.start..end - range.start,
                    highlight(*style, look),
                )
            })
        })
        .collect();
    let highlights = find::mark(highlights, &find::clip(marks, &range), look.found);
    let len = text.len();
    let styled = StyledText::new(text)
        .with_highlights(highlights)
        .with_font_family_overrides(code_fonts(&flat.styles, range.clone(), look));
    match flat
        .links
        .iter()
        .find(|(link, _)| link.start <= range.start && range.start < link.end)
    {
        Some((_, target)) => {
            let target = target.clone();
            // The whole word is one clickable stretch.
            InteractiveText::new(ElementId::Name(format!("{id:?}-w{index}").into()), styled)
                .on_click(std::iter::once(0..len).collect(), move |_, window, cx| {
                    follow(&target, window, cx)
                })
                .into_any_element()
        }
        None => styled.into_any_element(),
    }
}

/// A custom emoji's picture, `size` each way; an empty space while it
/// loads. One that moves loops.
pub fn emoji_picture(id: String, picture: Option<EmojiPicture>, size: Rems) -> AnyElement {
    let Some(picture) = picture else {
        return div().flex_none().size(size).into_any_element();
    };
    match picture.animated {
        // An animation remembers which frame it's on by its element's id:
        // without one, every redraw starts it again at the first frame.
        Some(animated) => img(animated)
            .id(ElementId::Name(id.into()))
            .flex_none()
            .size(size)
            .into_any_element(),
        None => img(picture.still).flex_none().size(size).into_any_element(),
    }
}

/// The short codes of the emoji in a message (custom ones among them), for
/// fetching their pictures.
pub fn emoji_codes(blocks: &[Block]) -> Vec<String> {
    fn inlines(content: &[Inline], codes: &mut Vec<String>) {
        for inline in content {
            match inline {
                Inline::Emoji(Emoji::ShortCode(code)) => codes.push(code.clone()),
                Inline::Bold(inner)
                | Inline::Italic(inner)
                | Inline::Strike(inner)
                | Inline::Spoiler(inner) => inlines(inner, codes),
                Inline::Link { label, .. } | Inline::Image { label, .. } => inlines(label, codes),
                _ => {}
            }
        }
    }
    fn blocks_of(blocks: &[Block], codes: &mut Vec<String>) {
        for block in blocks {
            match block {
                Block::Paragraph(content) | Block::Heading { content, .. } => {
                    inlines(content, codes)
                }
                Block::Quote(inner) => blocks_of(inner, codes),
                Block::List { items, .. } => {
                    items.iter().for_each(|item| inlines(&item.content, codes))
                }
                Block::Tasks(tasks) => tasks.iter().for_each(|task| inlines(&task.content, codes)),
                Block::BigEmoji(emoji) => {
                    codes.extend(emoji.iter().filter_map(|emoji| match emoji {
                        Emoji::ShortCode(code) => Some(code.clone()),
                        Emoji::Unicode(_) => None,
                    }))
                }
                _ => {}
            }
        }
    }
    let mut codes = Vec::new();
    blocks_of(blocks, &mut codes);
    codes
}

/// A link's preview, under the message: the site, the title, a line or two
/// of description, and the page's picture. Clicking it opens the link.
pub fn preview_card(
    id: String,
    preview: &LinkPreview,
    thumbnail: Option<Arc<Image>>,
    look: &Look,
    cx: &App,
) -> AnyElement {
    let url = preview.url.clone();
    let text = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(2.))
        .when_some(preview.site.clone(), |text, site| {
            text.child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .truncate()
                    .child(site),
            )
        })
        .when_some(preview.title.clone(), |text, title| {
            text.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(look.link)
                    .line_clamp(2)
                    .child(title),
            )
        })
        .when_some(preview.description.clone(), |text, description| {
            text.child(
                div()
                    .text_sm()
                    .text_color(look.muted)
                    .line_clamp(2)
                    .child(description),
            )
        });
    div()
        .id(ElementId::Name(id.into()))
        .mt_2()
        .flex()
        .gap_3()
        .pl_3()
        .py_1()
        .border_l_2()
        .border_color(look.link)
        .cursor_pointer()
        .child(text)
        .when_some(thumbnail, |card, thumbnail| {
            card.child(
                img(thumbnail)
                    .flex_none()
                    .size(px(64.))
                    .rounded(cx.theme().radius),
            )
        })
        .on_click(move |_, _, cx| {
            log::debug!("opening a link preview");
            cx.open_url(&url);
        })
        .into_any_element()
}

/// A message's blocks, top to bottom. `id` keeps its elements apart from
/// other messages'; `edited` adds "(edited)" after the last paragraph.
pub fn render(id: &str, blocks: &[Block], edited: bool, look: Look, cx: &App) -> AnyElement {
    let last_paragraph = blocks
        .iter()
        .rposition(|block| matches!(block, Block::Paragraph(_)));
    let mut children: Vec<AnyElement> = blocks
        .iter()
        .enumerate()
        .map(|(index, block)| {
            let note = (edited && Some(index) == last_paragraph).then_some("(edited)");
            render_block(format!("{id}-{index}"), block, note, &look, cx)
        })
        .collect();
    if edited && last_paragraph.is_none() {
        children.push(
            div()
                .text_color(look.muted)
                .child("(edited)")
                .into_any_element(),
        );
    }
    div()
        .flex()
        .flex_col()
        .children(children)
        .into_any_element()
}

fn render_block(
    id: String,
    block: &Block,
    note: Option<&str>,
    look: &Look,
    cx: &App,
) -> AnyElement {
    match block {
        Block::Paragraph(content) => paragraph(id.into(), flatten(content), note, look),
        Block::Heading { level, content } => div()
            .font_weight(FontWeight::BOLD)
            .when(*level <= 2, |heading| heading.text_lg())
            .child(paragraph(id.into(), flatten(content), None, look))
            .into_any_element(),
        Block::LineBreak => div().h(rems(0.6)).into_any_element(),
        Block::Code { language, lines } => {
            code_block(id, lines.join("\n"), language.as_deref(), look, cx)
        }
        Block::Math(text) => code_block(id, text.clone(), None, look, cx),
        Block::Quote(blocks) => {
            div()
                .my_1()
                .pl_3()
                .border_l_2()
                .border_color(look.muted)
                .text_color(look.muted)
                .flex()
                .flex_col()
                .children(blocks.iter().enumerate().map(|(index, block)| {
                    render_block(format!("{id}-{index}"), block, None, look, cx)
                }))
                .into_any_element()
        }
        Block::List { ordered, items } => {
            let rows = items.iter().enumerate().map(|(index, item)| {
                let marker = if *ordered {
                    format!("{}.", item.number.unwrap_or(index as u32 + 1))
                } else {
                    "•".to_owned()
                };
                list_row(
                    marker,
                    paragraph(
                        format!("{id}-{index}").into(),
                        flatten(&item.content),
                        None,
                        look,
                    ),
                    look,
                )
            });
            div().flex().flex_col().children(rows).into_any_element()
        }
        Block::Tasks(tasks) => {
            let rows = tasks.iter().enumerate().map(|(index, task)| {
                let marker = if task.done { "☑" } else { "☐" };
                list_row(
                    marker.to_owned(),
                    paragraph(
                        format!("{id}-{index}").into(),
                        flatten(&task.content),
                        None,
                        look,
                    ),
                    look,
                )
            });
            div().flex().flex_col().children(rows).into_any_element()
        }
        Block::BigEmoji(emoji) => div()
            .flex()
            .items_center()
            .gap_1()
            .text_3xl()
            .line_height(rems(2.6))
            .children(emoji.iter().enumerate().map(|(index, emoji)| match emoji {
                Emoji::ShortCode(code) if look.emoji.is_custom(code) => emoji_picture(
                    format!("{id}-big{index}"),
                    look.emoji.picture(code),
                    rems(2.6),
                ),
                emoji => div().child(emoji_text(emoji)).into_any_element(),
            }))
            .into_any_element(),
        Block::Unknown(_) => div().into_any_element(),
    }
}

fn list_row(marker: String, content: AnyElement, look: &Look) -> AnyElement {
    div()
        .flex()
        .gap_2()
        .child(
            div()
                .flex_none()
                .min_w(rems(1.))
                .text_color(look.muted)
                .child(marker),
        )
        .child(div().flex_1().min_w_0().child(content))
        .into_any_element()
}

/// A code block, in colour when it names a language we know (```py), under
/// a title bar: the language on the left, a button that copies the code on
/// the right.
fn code_block(
    id: String,
    text: String,
    language: Option<&str>,
    look: &Look,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colours = match language {
        // Not wanted (the default): plain, and nothing worked out.
        Some(_) if !Settings::get(cx).code_colors => Vec::new(),
        // Plain until worked out, off the main thread (see `code_highlight`).
        Some(language) => crate::code_highlight::highlights(language, &text)
            .map(|found| {
                found
                    .iter()
                    .filter_map(|(range, name)| {
                        Some((range.clone(), theme.highlight_theme.style(name)?))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    };
    // The find bar's matches, over the colours.
    let colours = find::mark(colours, &look.marks(&text), look.found);
    // The language as it was written (`py`): a proper name ("Python")
    // would need the languages' definitions, loaded only for Code colors,
    // and would change as they came in.
    let label = language.map(str::to_owned);
    let title_bar = div()
        .flex()
        .items_center()
        .justify_between()
        .pl(px(8.))
        .pr(px(4.))
        .py(px(2.))
        // The block's corners are rounded; the bar's top ones follow them.
        .rounded_t(theme.radius)
        .bg(look.code_bar)
        .border_b_1()
        .border_color(look.code_rule)
        .text_size(rems(0.8))
        .text_color(look.muted)
        .child(label.unwrap_or_default())
        .child(
            Clipboard::new(SharedString::from(format!("{id}-copy")))
                .value(text.clone())
                .tooltip("Copy")
                .on_copied(|code, _, _| {
                    log::debug!("code block: copied {} bytes", code.len());
                })
                .xsmall(),
        );
    div()
        .my_1()
        .rounded(theme.radius)
        .bg(look.code_background)
        .font_family(theme.mono_font_family.clone())
        .child(title_bar)
        .child(
            div()
                .px(px(8.))
                .py(px(7.))
                .text_sm()
                .child(StyledText::new(text).with_highlights(colours)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Style, Target, emoji_text, flatten, standard_emoji};
    use rocketchat_api::markup::{Emoji, Inline};

    #[test]
    fn standard_short_codes_both_ways() {
        assert_eq!(standard_emoji("slight_smile"), Some("🙂"));
        assert_eq!(standard_emoji("slightly_smiling_face"), Some("🙂"));
        assert_eq!(standard_emoji("thumbsup_tone3"), Some("👍🏽"));
        assert_eq!(standard_emoji("partyparrot"), None);
    }

    fn text(text: &str) -> Inline {
        Inline::Text(text.into())
    }

    #[test]
    fn flattens_styles_and_links() {
        let flat = flatten(&[
            Inline::Link {
                url: "https://chat/quoted".into(),
                label: vec![text(" ")],
            },
            text(" see "),
            Inline::Bold(vec![text("this "), Inline::Italic(vec![text("now")])]),
            text(": "),
            Inline::Link {
                url: "https://example.com".into(),
                label: vec![text("docs")],
            },
            Inline::MentionUser("gracem".into()),
        ]);
        assert_eq!(flat.text, "see this now: docs@gracem");
        let bold = Style {
            bold: true,
            ..Style::default()
        };
        assert_eq!(flat.styles[0], (4..9, bold));
        assert_eq!(
            flat.styles[1],
            (
                9..12,
                Style {
                    italic: true,
                    ..bold
                }
            )
        );
        assert_eq!(
            flat.links,
            [
                (14..18, Target::Url("https://example.com".to_owned())),
                (18..25, Target::Person("gracem".to_owned())),
            ]
        );
        assert!(
            flat.styles
                .iter()
                .any(|(range, style)| style.mention && *range == (18..25))
        );
    }

    #[test]
    fn emoji_as_text() {
        assert_eq!(emoji_text(&Emoji::ShortCode("smile".into())), "😄");
        assert_eq!(
            emoji_text(&Emoji::ShortCode("partyparrot".into())),
            ":partyparrot:"
        );
        assert_eq!(emoji_text(&Emoji::Unicode("👍".into())), "👍");
    }

    #[test]
    fn custom_emoji_hold_a_place() {
        let flat = flatten(&[
            text("party "),
            Inline::Emoji(Emoji::ShortCode("partyparrot".into())),
            Inline::Emoji(Emoji::ShortCode("smile".into())),
        ]);
        assert_eq!(flat.text, "party \u{FFFC}😄");
        assert_eq!(flat.emoji, [(6..9, "partyparrot".to_owned())]);
    }
}
