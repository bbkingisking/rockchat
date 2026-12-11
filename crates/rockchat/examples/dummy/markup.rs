//! A small stand-in for Rocket.Chat's message parser: turns a message's
//! text into the `md` tree the real server sends, for the subset our
//! made-up messages use. Lines starting `- ` become a list, a line starting
//! ``` ``` ``` starts a code block, and within lines: `*bold*` (or
//! `**bold**`), `_italic_`, `~strike~`, `` `code` ``, links, `:emoji:`,
//! `@mentions` and `#channels`. Also the link previews (`urls`) and the
//! custom emoji.

use serde_json::{Value, json};

/// The server's custom emoji: name, aliases and a colour for its picture.
pub const CUSTOM_EMOJI: &[(&str, &[&str], [u8; 3])] = &[
    ("partyparrot", &["parrot"], [0xE0, 0x40, 0x90]),
    ("shipit", &[], [0x30, 0xA0, 0x60]),
    ("rockchat", &["rc"], [0x50, 0x70, 0xE0]),
];

pub fn custom_emoji_json() -> Value {
    let emojis: Vec<Value> = CUSTOM_EMOJI
        .iter()
        .enumerate()
        .map(|(i, (name, aliases, _))| {
            json!({
                "_id": format!("emoji{i}"),
                "name": name,
                "aliases": aliases,
                "extension": "png",
                "_updatedAt": "2026-01-01T00:00:00.000Z",
            })
        })
        .collect();
    json!({ "emojis": { "update": emojis, "remove": [] }, "success": true })
}

/// The `md` tree for a message's text.
pub fn parse(text: &str) -> Value {
    let mut blocks = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(language) = line.strip_prefix("```") {
            let mut code = Vec::new();
            for line in lines.by_ref() {
                if line.starts_with("```") {
                    break;
                }
                code.push(json!({ "type": "CODE_LINE", "value": plain(line) }));
            }
            blocks.push(json!({ "type": "CODE", "language": language.trim(), "value": code }));
        } else if line.starts_with("- ") {
            let mut items = vec![line];
            while let Some(next) = lines.next_if(|next| next.starts_with("- ")) {
                items.push(next);
            }
            let items: Vec<Value> = items
                .iter()
                .map(|item| json!({ "type": "LIST_ITEM", "value": inline(&item[2..]) }))
                .collect();
            blocks.push(json!({ "type": "UNORDERED_LIST", "value": items }));
        } else if line.trim().is_empty() {
            blocks.push(json!({ "type": "LINE_BREAK", "value": null }));
        } else if let Some(emoji) = only_emoji(line) {
            blocks.push(json!({ "type": "BIG_EMOJI", "value": emoji }));
        } else {
            blocks.push(json!({ "type": "PARAGRAPH", "value": inline(line) }));
        }
    }
    Value::Array(blocks)
}

/// The app's repository, for the demo's link.
pub const REPOSITORY: &str = "https://github.com/bbkingisking/rockchat";

/// The previews for a message's links: example.com links get one, and the
/// app's own repository (any page of it) gets GitHub's, with the app's social preview
/// picture (`assets/og-image.png`) as GitHub would show it once uploaded.
pub fn urls(text: &str) -> Value {
    let urls: Vec<Value> = text
        .split_whitespace()
        .filter(|word| word.starts_with("https://") || word.starts_with("http://"))
        .map(|url| {
            let url = url.trim_end_matches(['.', ',', ')', '!']);
            let host = url.split('/').nth(2).unwrap_or("");
            let meta = if host == "example.com" {
                json!({
                    "ogTitle": "Getting started",
                    "ogDescription": "Everything you need to set up, from installing to your first message.",
                    "ogSiteName": "Example Docs",
                    // A picture somewhere: the real server's are on other
                    // sites; this one is ours, which needs no login either.
                    "ogImage": format!("http://localhost:{}/avatar/example.com?size=256", port()),
                })
            } else if let Some(page) = url.trim_end_matches('/').strip_prefix(REPOSITORY) {
                // GitHub's titles: the repository's own, or a page's in it.
                let title = match page {
                    "" => "GitHub - bbkingisking/rockchat: A rock-solid RocketChat client.",
                    "/releases" => "Releases · bbkingisking/rockchat",
                    _ => "bbkingisking/rockchat",
                };
                json!({
                    "ogTitle": title,
                    "ogDescription": "A rock-solid RocketChat client. Contribute to bbkingisking/rockchat development by creating an account on GitHub.",
                    "ogSiteName": "GitHub",
                    "ogImage": format!("http://localhost:{}/og-image.png", port()),
                    "ogImageWidth": "1280",
                    "ogImageHeight": "640",
                })
            } else {
                json!({})
            };
            json!({
                "url": url,
                "meta": meta,
                "headers": { "contentType": "text/html; charset=utf-8" },
                "parsedUrl": { "host": host, "hostname": host, "protocol": "https:" },
            })
        })
        .collect();
    Value::Array(urls)
}

/// The port we're on, as main.rs picks it.
fn port() -> u16 {
    std::env::var("DUMMY_PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(3000)
}

fn plain(text: &str) -> Value {
    json!({ "type": "PLAIN_TEXT", "value": text })
}

/// A line that is only one to three `:emoji:`.
fn only_emoji(line: &str) -> Option<Vec<Value>> {
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.is_empty() || words.len() > 3 {
        return None;
    }
    words
        .iter()
        .map(|word| {
            let code = word.strip_prefix(':')?.strip_suffix(':')?;
            (!code.is_empty() && !code.contains(':')).then(|| emoji(code))
        })
        .collect()
}

fn emoji(code: &str) -> Value {
    json!({ "type": "EMOJI", "value": plain(code), "shortCode": code })
}

fn inline(text: &str) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut plain_run = String::new();
    let mut rest = text;
    let flush = |run: &mut String, nodes: &mut Vec<Value>| {
        if !run.is_empty() {
            nodes.push(plain(run));
            run.clear();
        }
    };
    while let Some(c) = rest.chars().next() {
        let before = text[..text.len() - rest.len()].chars().last();
        let at_word_start = before.is_none_or(|b| b.is_whitespace() || "([".contains(b));
        // A delimited span: the kind, its delimiter and what's inside.
        let span = |delimiter: &str| -> Option<(&str, usize)> {
            let inner = rest.strip_prefix(delimiter)?;
            let end = inner.find(delimiter)?;
            (end > 0).then(|| (&inner[..end], delimiter.len() * 2 + end))
        };
        let found: Option<(Value, usize)> = match c {
            '*' => span("**")
                .or_else(|| span("*"))
                .map(|(inner, len)| (json!({ "type": "BOLD", "value": inline(inner) }), len)),
            '_' if at_word_start => span("_")
                .map(|(inner, len)| (json!({ "type": "ITALIC", "value": inline(inner) }), len)),
            '~' => span("~")
                .map(|(inner, len)| (json!({ "type": "STRIKE", "value": inline(inner) }), len)),
            '`' => span("`")
                .map(|(inner, len)| (json!({ "type": "INLINE_CODE", "value": plain(inner) }), len)),
            ':' => span(":")
                .filter(|(inner, _)| {
                    inner
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_+-".contains(c))
                })
                .map(|(inner, len)| (emoji(inner), len)),
            '@' | '#' if at_word_start => {
                let name: String = rest[1..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
                    .collect();
                let name = name.trim_end_matches('.');
                (!name.is_empty()).then(|| {
                    let kind = if c == '@' {
                        "MENTION_USER"
                    } else {
                        "MENTION_CHANNEL"
                    };
                    (
                        json!({ "type": kind, "value": plain(name) }),
                        1 + name.len(),
                    )
                })
            }
            'h' if at_word_start
                && (rest.starts_with("https://") || rest.starts_with("http://")) =>
            {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let url = rest[..end].trim_end_matches(['.', ',', ')', '!']);
                Some((
                    json!({ "type": "LINK", "value": { "src": plain(url), "label": [plain(url)] } }),
                    url.len(),
                ))
            }
            _ => None,
        };
        match found {
            Some((node, len)) => {
                flush(&mut plain_run, &mut nodes);
                nodes.push(node);
                rest = &rest[len..];
            }
            None => {
                plain_run.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    flush(&mut plain_run, &mut nodes);
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_our_messages_use() {
        let md = parse("That's **really** _nice_, see https://example.com/x. :shipit: @gracem");
        let kinds: Vec<&str> = md[0]["value"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "PLAIN_TEXT",
                "BOLD",
                "PLAIN_TEXT",
                "ITALIC",
                "PLAIN_TEXT",
                "LINK",
                "PLAIN_TEXT",
                "EMOJI",
                "PLAIN_TEXT",
                "MENTION_USER"
            ]
        );
        assert_eq!(parse(":partyparrot: :shipit:")[0]["type"], "BIG_EMOJI");
        assert_eq!(parse("- a\n- b")[0]["value"].as_array().unwrap().len(), 2);
        assert_eq!(parse("```rust\nfn x() {}\n```")[0]["type"], "CODE");
        assert_eq!(
            urls("see https://example.com/docs.")[0]["meta"]["ogTitle"],
            "Getting started"
        );
    }
}
