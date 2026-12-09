//! A message's formatting, as the server parsed it: the `md` field, a tree
//! from Rocket.Chat's message parser (bold, links, mentions, lists, code,
//! emoji…). Rocket.Chat's markdown is its own dialect (`*bold*`, `_italic_`,
//! `~strike~`), so following the server's tree shows messages as its own
//! clients do.
//!
//! Read leniently, part by part: something this doesn't know becomes
//! `Unknown` with its type's name, and the rest of the message still reads.
//! Also here: a message's link previews (`urls`) and the server's custom
//! emoji (`emoji-custom.list`). Plain types, no networking.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A block: a paragraph, a heading, a code block, a quote, a list…
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Vec<Inline>),
    Heading {
        level: u8,
        content: Vec<Inline>,
    },
    /// A fenced code block, line by line.
    Code {
        language: Option<String>,
        lines: Vec<String>,
    },
    Quote(Vec<Block>),
    List {
        ordered: bool,
        items: Vec<ListItem>,
    },
    /// A checklist: `- [x] done`.
    Tasks(Vec<Task>),
    /// A message that is only emoji (up to three), shown large.
    BigEmoji(Vec<Emoji>),
    LineBreak,
    /// A block of maths (KaTeX), as written.
    Math(String),
    /// A kind this doesn't know, by name.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    /// An ordered list's number for it, when the server gives one.
    pub number: Option<u32>,
    pub content: Vec<Inline>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub done: bool,
    pub content: Vec<Inline>,
}

/// Text within a block.
#[derive(Debug, Clone, PartialEq)]
pub enum Inline {
    Text(String),
    Bold(Vec<Inline>),
    Italic(Vec<Inline>),
    Strike(Vec<Inline>),
    Code(String),
    Link {
        url: String,
        label: Vec<Inline>,
    },
    /// `@username`, or `@all` and `@here`.
    MentionUser(String),
    /// `#channel`.
    MentionChannel(String),
    Emoji(Emoji),
    /// Maths (KaTeX) within text, as written.
    Math(String),
    /// Hidden until revealed.
    Spoiler(Vec<Inline>),
    Image {
        url: String,
        label: Vec<Inline>,
    },
    /// A kind this doesn't know, by name.
    Unknown(String),
}

/// An emoji: a short code (`smile` for `:smile:`, also the server's custom
/// ones) or a Unicode one, as typed.
#[derive(Debug, Clone, PartialEq)]
pub enum Emoji {
    ShortCode(String),
    Unicode(String),
}

/// Reads a message's `md` field.
pub fn parse(md: &Value) -> Vec<Block> {
    md.as_array()
        .map(|blocks| blocks.iter().map(block).collect())
        .unwrap_or_default()
}

fn kind(node: &Value) -> &str {
    node.get("type").and_then(Value::as_str).unwrap_or("")
}

fn text_of(node: &Value) -> String {
    match node.get("value") {
        Some(Value::String(text)) => text.clone(),
        // A PLAIN_TEXT node wrapped as the value.
        Some(inner @ Value::Object(_)) => text_of(inner),
        _ => String::new(),
    }
}

fn inlines(value: Option<&Value>) -> Vec<Inline> {
    match value {
        Some(Value::Array(nodes)) => nodes.iter().map(inline).collect(),
        Some(node @ Value::Object(_)) => vec![inline(node)],
        _ => Vec::new(),
    }
}

fn block(node: &Value) -> Block {
    let value = node.get("value");
    match kind(node) {
        "PARAGRAPH" => Block::Paragraph(inlines(value)),
        "HEADING" => Block::Heading {
            level: node
                .get("level")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 6) as u8,
            content: inlines(value),
        },
        "CODE" => Block::Code {
            language: node
                .get("language")
                .and_then(Value::as_str)
                .filter(|language| !language.is_empty() && *language != "none")
                .map(str::to_owned),
            lines: value
                .and_then(Value::as_array)
                .map(|lines| lines.iter().map(text_of).collect())
                .unwrap_or_default(),
        },
        "QUOTE" => Block::Quote(
            value
                .and_then(Value::as_array)
                .map(|blocks| blocks.iter().map(block).collect())
                .unwrap_or_default(),
        ),
        kind @ ("UNORDERED_LIST" | "ORDERED_LIST") => Block::List {
            ordered: kind == "ORDERED_LIST",
            items: value
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| ListItem {
                            number: item.get("number").and_then(Value::as_u64).map(|n| n as u32),
                            content: inlines(item.get("value")),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        },
        "TASKS" => Block::Tasks(
            value
                .and_then(Value::as_array)
                .map(|tasks| {
                    tasks
                        .iter()
                        .map(|task| Task {
                            done: task.get("status").and_then(Value::as_bool).unwrap_or(false),
                            content: inlines(task.get("value")),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "BIG_EMOJI" => Block::BigEmoji(
            value
                .and_then(Value::as_array)
                .map(|emoji| emoji.iter().filter_map(emoji_of).collect())
                .unwrap_or_default(),
        ),
        "LINE_BREAK" => Block::LineBreak,
        "KATEX" => Block::Math(text_of(node)),
        other => Block::Unknown(other.to_owned()),
    }
}

fn inline(node: &Value) -> Inline {
    let value = node.get("value");
    match kind(node) {
        "PLAIN_TEXT" => Inline::Text(text_of(node)),
        "BOLD" => Inline::Bold(inlines(value)),
        "ITALIC" => Inline::Italic(inlines(value)),
        "STRIKE" => Inline::Strike(inlines(value)),
        "INLINE_CODE" => Inline::Code(text_of(node)),
        "LINK" => Inline::Link {
            url: value
                .and_then(|v| v.get("src"))
                .map(text_of)
                .unwrap_or_default(),
            label: inlines(value.and_then(|v| v.get("label"))),
        },
        "IMAGE" => Inline::Image {
            url: value
                .and_then(|v| v.get("src"))
                .map(text_of)
                .unwrap_or_default(),
            label: inlines(value.and_then(|v| v.get("label"))),
        },
        "MENTION_USER" => Inline::MentionUser(text_of(node)),
        "MENTION_CHANNEL" => Inline::MentionChannel(text_of(node)),
        "EMOJI" => emoji_of(node)
            .map(Inline::Emoji)
            .unwrap_or_else(|| Inline::Unknown("EMOJI".into())),
        "INLINE_KATEX" => Inline::Math(text_of(node)),
        "SPOILER" => Inline::Spoiler(inlines(value)),
        other => Inline::Unknown(other.to_owned()),
    }
}

fn emoji_of(node: &Value) -> Option<Emoji> {
    if let Some(unicode) = node.get("unicode").and_then(Value::as_str) {
        return Some(Emoji::Unicode(unicode.to_owned()));
    }
    node.get("shortCode")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| Some(text_of(node)).filter(|code| !code.is_empty()))
        .map(|code| Emoji::ShortCode(code.trim_matches(':').to_owned()))
}

/// The kinds in a tree, by the server's names (`BOLD`, `LINK`, and
/// `?NAME` for unknown ones), once per occurrence: for the probe.
pub fn kinds(blocks: &[Block]) -> Vec<String> {
    let mut found = Vec::new();
    for block in blocks {
        block_kinds(block, &mut found);
    }
    found
}

fn block_kinds(block: &Block, found: &mut Vec<String>) {
    let name = match block {
        Block::Paragraph(content) | Block::Heading { content, .. } => {
            inline_kinds(content, found);
            if matches!(block, Block::Paragraph(_)) {
                "PARAGRAPH"
            } else {
                "HEADING"
            }
        }
        Block::Code { .. } => "CODE",
        Block::Quote(blocks) => {
            blocks.iter().for_each(|block| block_kinds(block, found));
            "QUOTE"
        }
        Block::List { ordered, items } => {
            items
                .iter()
                .for_each(|item| inline_kinds(&item.content, found));
            if *ordered {
                "ORDERED_LIST"
            } else {
                "UNORDERED_LIST"
            }
        }
        Block::Tasks(tasks) => {
            tasks
                .iter()
                .for_each(|task| inline_kinds(&task.content, found));
            "TASKS"
        }
        Block::BigEmoji(_) => "BIG_EMOJI",
        Block::LineBreak => "LINE_BREAK",
        Block::Math(_) => "KATEX",
        Block::Unknown(name) => {
            found.push(format!("?{name}"));
            return;
        }
    };
    found.push(name.to_owned());
}

fn inline_kinds(content: &[Inline], found: &mut Vec<String>) {
    for inline in content {
        let name = match inline {
            Inline::Text(_) => "PLAIN_TEXT",
            Inline::Bold(inner)
            | Inline::Italic(inner)
            | Inline::Strike(inner)
            | Inline::Spoiler(inner) => {
                inline_kinds(inner, found);
                match inline {
                    Inline::Bold(_) => "BOLD",
                    Inline::Italic(_) => "ITALIC",
                    Inline::Strike(_) => "STRIKE",
                    _ => "SPOILER",
                }
            }
            Inline::Code(_) => "INLINE_CODE",
            Inline::Link { label, .. } | Inline::Image { label, .. } => {
                inline_kinds(label, found);
                if matches!(inline, Inline::Link { .. }) {
                    "LINK"
                } else {
                    "IMAGE"
                }
            }
            Inline::MentionUser(_) => "MENTION_USER",
            Inline::MentionChannel(_) => "MENTION_CHANNEL",
            Inline::Emoji(Emoji::ShortCode(_)) => "EMOJI (short code)",
            Inline::Emoji(Emoji::Unicode(_)) => "EMOJI (unicode)",
            Inline::Math(_) => "INLINE_KATEX",
            Inline::Unknown(name) => {
                found.push(format!("?{name}"));
                continue;
            }
        };
        found.push(name.to_owned());
    }
}

/// A link in a message, with the preview the server fetched for it, if any.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LinkPreview {
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    /// A picture for it, from the linked page: on that page's server.
    pub image: Option<String>,
    /// The site's name, or its host.
    pub site: Option<String>,
}

impl LinkPreview {
    /// Reads one of a message's `urls`. `None` without a URL.
    pub fn from_json(url: &Value) -> Option<Self> {
        let link = url.get("url")?.as_str()?.to_owned();
        let meta = url.get("meta");
        let field = |names: &[&str]| {
            names.iter().find_map(|name| {
                meta?
                    .get(*name)?
                    .as_str()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            })
        };
        Some(Self {
            title: field(&[
                "ogTitle",
                "twitterTitle",
                "title",
                "pageTitle",
                "oembedTitle",
            ]),
            description: field(&["ogDescription", "twitterDescription", "description"]),
            image: field(&[
                "ogImage",
                "ogImageSecureUrl",
                "ogImageUrl",
                "twitterImage",
                "oembedThumbnailUrl",
            ]),
            site: field(&["ogSiteName", "oembedProviderName"]).or_else(|| {
                url.get("parsedUrl")
                    .and_then(|parsed| parsed.get("host"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }),
            url: link,
        })
    }

    /// Whether there's anything to preview beyond the link itself.
    pub fn has_preview(&self) -> bool {
        self.title.is_some() || self.description.is_some() || self.image.is_some()
    }
}

/// One of the server's custom emoji: `:name:`, or any of its aliases.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct CustomEmoji {
    #[serde(rename = "_id")]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// The picture's file extension: `png`, `gif`…
    pub extension: String,
}

impl CustomEmoji {
    /// Where its picture is on the server: `/emoji-custom/<name>.<ext>`.
    pub fn path(&self) -> String {
        format!(
            "/emoji-custom/{}.{}",
            encode(&self.name),
            encode(&self.extension)
        )
    }
}

/// Percent-encodes all but letters, digits and `-_.~`, for a URL's path.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// The body of `GET /api/v1/emoji-custom.list`.
#[derive(Debug, Deserialize)]
pub(crate) struct CustomEmojiResponse {
    pub emojis: CustomEmojiLists,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CustomEmojiLists {
    #[serde(default)]
    pub update: Vec<CustomEmoji>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_servers_tree() {
        let md = json!([
            { "type": "PARAGRAPH", "value": [
                { "type": "PLAIN_TEXT", "value": "see " },
                { "type": "BOLD", "value": [{ "type": "PLAIN_TEXT", "value": "this" }] },
                { "type": "PLAIN_TEXT", "value": " " },
                { "type": "LINK", "value": {
                    "src": { "type": "PLAIN_TEXT", "value": "https://example.com" },
                    "label": [{ "type": "PLAIN_TEXT", "value": "example" }]
                }},
                { "type": "MENTION_USER", "value": { "type": "PLAIN_TEXT", "value": "gracem" } },
                { "type": "EMOJI", "value": { "type": "PLAIN_TEXT", "value": "partyparrot" }, "shortCode": "partyparrot" },
                { "type": "SOMETHING_NEW", "value": [] }
            ]},
            { "type": "CODE", "language": "rust", "value": [
                { "type": "CODE_LINE", "value": { "type": "PLAIN_TEXT", "value": "fn main() {}" } }
            ]}
        ]);
        let blocks = parse(&md);
        assert_eq!(
            blocks,
            [
                Block::Paragraph(vec![
                    Inline::Text("see ".into()),
                    Inline::Bold(vec![Inline::Text("this".into())]),
                    Inline::Text(" ".into()),
                    Inline::Link {
                        url: "https://example.com".into(),
                        label: vec![Inline::Text("example".into())],
                    },
                    Inline::MentionUser("gracem".into()),
                    Inline::Emoji(Emoji::ShortCode("partyparrot".into())),
                    Inline::Unknown("SOMETHING_NEW".into()),
                ]),
                Block::Code {
                    language: Some("rust".into()),
                    lines: vec!["fn main() {}".into()],
                },
            ]
        );
        assert!(kinds(&blocks).contains(&"?SOMETHING_NEW".to_owned()));
        assert!(parse(&json!(null)).is_empty());
    }

    #[test]
    fn reads_link_previews() {
        let url = json!({
            "url": "https://example.com/post",
            "meta": { "ogTitle": "A post", "ogDescription": " ", "ogImage": "https://example.com/p.png" },
            "parsedUrl": { "host": "example.com" }
        });
        let preview = LinkPreview::from_json(&url).unwrap();
        assert_eq!(preview.title.as_deref(), Some("A post"));
        assert_eq!(preview.description, None);
        assert_eq!(preview.site.as_deref(), Some("example.com"));
        assert!(preview.has_preview());
        let bare = LinkPreview::from_json(&json!({ "url": "https://example.com" })).unwrap();
        assert!(!bare.has_preview());
    }

    #[test]
    fn custom_emoji_paths() {
        let emoji: CustomEmoji = serde_json::from_value(json!({
            "_id": "e1", "name": "party parrot", "extension": "gif"
        }))
        .unwrap();
        assert_eq!(emoji.path(), "/emoji-custom/party%20parrot.gif");
        assert!(emoji.aliases.is_empty());
    }
}
