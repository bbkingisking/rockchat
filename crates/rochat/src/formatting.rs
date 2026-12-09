//! A message's formatting, drawn: the server's parsed tree
//! (`rocketchat_api::markup`) as GPUI elements. Paragraphs are styled text
//! with clickable links; blocks (lists, quotes, code) are boxes around them.
//!
//! Each paragraph is first flattened into one string plus styled stretches
//! ([`flatten`]), which is plain data and tested on its own.

use std::ops::Range;

use gpui_kit::component::ActiveTheme;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::markup::{Block, Emoji, Inline};

/// Colours for one bubble: mine and theirs differ.
#[derive(Clone, Copy)]
pub struct Look {
    pub muted: Hsla,
    pub link: Hsla,
    pub mention: Hsla,
    pub code_background: Hsla,
}

impl Look {
    pub fn new(text: Hsla, mine: bool, cx: &App) -> Self {
        let theme = cx.theme();
        Self {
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
        }
    }
}

/// A paragraph, flattened: its text, styled stretches and links.
#[derive(Debug, Default, PartialEq)]
pub struct Flat {
    pub text: String,
    pub styles: Vec<(Range<usize>, Style)>,
    /// Each link's stretch and where it goes.
    pub links: Vec<(Range<usize>, String)>,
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
            flat.links.push((start..flat.text.len(), url.clone()));
        }
        Inline::MentionUser(name) => push_text(
            flat,
            &format!("@{name}"),
            Style {
                mention: true,
                ..style
            },
        ),
        Inline::MentionChannel(name) => push_text(
            flat,
            &format!("#{name}"),
            Style {
                mention: true,
                ..style
            },
        ),
        Inline::Emoji(emoji) => push_text(flat, &emoji_text(emoji), style),
        Inline::Unknown(_) => {}
    }
}

/// An emoji as text: Unicode ones as they are, short codes through the
/// usual table (`smile` → 😄), and others (the server's own) as `:name:`.
pub fn emoji_text(emoji: &Emoji) -> String {
    match emoji {
        Emoji::Unicode(text) => text.clone(),
        Emoji::ShortCode(code) => emojis::get_by_shortcode(code)
            .map(|emoji| emoji.as_str().to_owned())
            .unwrap_or_else(|| format!(":{code}:")),
    }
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
        highlight.background_color = Some(look.code_background);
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

/// A paragraph as text, links opening in the browser. `note` is added at
/// the end in grey: "(edited)".
fn paragraph(id: ElementId, flat: Flat, note: Option<&str>, look: &Look) -> AnyElement {
    let Flat {
        mut text,
        styles,
        links,
    } = flat;
    let mut highlights: Vec<_> = styles
        .into_iter()
        .map(|(range, style)| (range, highlight(style, look)))
        .collect();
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
    let styled = StyledText::new(text).with_highlights(highlights);
    if links.is_empty() {
        return styled.into_any_element();
    }
    let (ranges, urls): (Vec<_>, Vec<_>) = links.into_iter().unzip();
    InteractiveText::new(id, styled)
        .on_click(ranges, move |index, _, cx| {
            if let Some(url) = urls.get(index) {
                log::debug!("opening a link from a message");
                cx.open_url(url);
            }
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
        Block::Code { lines, .. } => code_block(lines.join("\n"), look, cx),
        Block::Math(text) => code_block(text.clone(), look, cx),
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
            .text_3xl()
            .line_height(rems(2.6))
            .child(emoji.iter().map(emoji_text).collect::<Vec<_>>().join(" "))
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

fn code_block(text: String, look: &Look, cx: &App) -> AnyElement {
    div()
        .my_1()
        .px_2()
        .py_1()
        .rounded(cx.theme().radius)
        .bg(look.code_background)
        .font_family(cx.theme().mono_font_family.clone())
        .text_sm()
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Style, emoji_text, flatten};
    use rocketchat_api::markup::{Emoji, Inline};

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
        assert_eq!(flat.links, [(14..18, "https://example.com".to_owned())]);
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
}
