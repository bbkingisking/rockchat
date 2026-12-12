//! Finding text in a room: what the find bar asks the server for, and where
//! what it typed shows in a message's text. Plain data, tested on its own;
//! the bar itself is in `room_view`.
//!
//! The server's `chat.search` takes a regular expression between slashes,
//! which matches anywhere in a message, as a browser's find does. (Plain
//! words go to its whole-word index instead: "depl" finds nothing there,
//! and "deploy" also finds "deployed", which the text wouldn't show.) So
//! what's typed is always sent as one, escaped unless it's meant as one,
//! and the same pattern marks the matches here. Case is always ignored.

use std::ops::Range;

use fancy_regex::{Regex, RegexBuilder};
use gpui_kit::HighlightStyle;

/// The most matches marked in one stretch of text: a pattern like `.` would
/// otherwise mark every letter of a long message, one by one.
const MOST_MARKS: usize = 200;

/// The most steps one search of one stretch of text may backtrack before
/// it gives up (fancy-regex's own default is a million). Matching runs on
/// the main thread, for every message on screen, every frame: a pattern
/// that backtracks badly mustn't make scrolling stutter. Only lookaround
/// and backreferences backtrack; fancy-regex hands any other pattern to
/// the `regex` crate, which takes time in step with the text.
const MOST_BACKTRACKING: usize = 10_000;

/// One search: what's sent, and the pattern for marking the text.
#[derive(Debug, Clone)]
pub struct Query {
    /// For `chat.search`: the pattern between slashes, case ignored.
    pub server: String,
    pub pattern: Regex,
}

/// The search for `typed`, as a regular expression (`regex`) or as text.
/// `None` for nothing to search; an error for a regular expression that
/// isn't one.
pub fn query(typed: &str, regex: bool) -> Result<Option<Query>, String> {
    if typed.trim().is_empty() {
        return Ok(None);
    }
    let source = if regex {
        typed.to_owned()
    } else {
        fancy_regex::escape(typed).into_owned()
    };
    // Checked here before it's sent: the server says little about a bad one.
    let pattern = RegexBuilder::new(&format!("(?i){source}"))
        .backtrack_limit(MOST_BACKTRACKING)
        .build()
        .map_err(|error| error.to_string())?;
    Ok(Some(Query {
        server: format!("/{}/i", without_slashes(&source)),
        pattern,
    }))
}

/// `pattern` with each slash (`/`, or `\/` escaped) written `\x2F`, which
/// matches the same: the server cuts its `/pattern/flags` at every slash,
/// even an escaped one (see the probe).
fn without_slashes(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '/' => out.push_str(r"\x2F"),
            // An escape and what it escapes, as they are, unless that's
            // a slash.
            '\\' => match chars.next() {
                Some('/') => out.push_str(r"\x2F"),
                Some(next) => {
                    out.push('\\');
                    out.push(next);
                }
                None => out.push('\\'),
            },
            c => out.push(c),
        }
    }
    out
}

/// Where `pattern` matches in `text`, in order and apart. Empty matches
/// (a pattern like `a*`) mark nothing.
pub fn matches(pattern: &Regex, text: &str) -> Vec<Range<usize>> {
    pattern
        .find_iter(text)
        // An error (a pattern too costly to run) ends the marking there.
        .map_while(Result::ok)
        .filter(|found| !found.range().is_empty())
        .take(MOST_MARKS)
        .map(|found| found.range())
        .collect()
}

/// `highlights` (in order and apart, as GPUI takes them) with `marks` laid
/// over them in `mark`'s background: where they cross, the stretch is cut
/// so each piece has both. A stretch with a background of its own (hidden
/// text) keeps it, so marking doesn't give it away.
pub fn mark(
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    marks: &[Range<usize>],
    mark: HighlightStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if marks.is_empty() {
        return highlights;
    }
    let mut cuts: Vec<usize> = highlights
        .iter()
        .map(|(range, _)| range)
        .chain(marks)
        .flat_map(|range| [range.start, range.end])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    for piece in cuts.windows(2) {
        let (start, end) = (piece[0], piece[1]);
        let base = highlights
            .iter()
            .find(|(range, _)| range.start <= start && end <= range.end)
            .map(|(_, style)| *style);
        let marked = marks
            .iter()
            .any(|range| range.start <= start && end <= range.end);
        let style = match (base, marked) {
            (None, false) => continue,
            (Some(style), false) => style,
            (Some(style), true) if style.background_color.is_some() => style,
            (base, true) => base.unwrap_or_default().highlight(mark),
        };
        out.push((start..end, style));
    }
    out
}

/// `ranges` within `within`, counted from its start: for a piece of a
/// longer text (a word, in a paragraph with custom emoji).
pub fn clip(ranges: &[Range<usize>], within: &Range<usize>) -> Vec<Range<usize>> {
    ranges
        .iter()
        .filter_map(|range| {
            let start = range.start.max(within.start);
            let end = range.end.min(within.end);
            (start < end).then(|| start - within.start..end - within.start)
        })
        .collect()
}

#[cfg(test)]
// One match is written `[0..8]`: a list of one range, not the numbers in it.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use gpui_kit::{FontWeight, Hsla};

    fn ranges(typed: &str, regex: bool, text: &str) -> Vec<Range<usize>> {
        let query = query(typed, regex).unwrap().unwrap();
        matches(&query.pattern, text)
    }

    #[test]
    fn text_is_found_anywhere_case_ignored() {
        assert_eq!(ranges("depl", false, "Deployed, redeploy"), [0..4, 12..16]);
    }

    #[test]
    fn a_pattern_that_backtracks_badly_gives_up_quickly() {
        // Nested repeats and a backreference, against a long run of `a`s
        // with no `b`: tried in full, that would take ages. (At the old
        // limit of a million steps, about a third of a second.)
        let started = std::time::Instant::now();
        assert!(ranges(r"(a*)*\1b", true, &"a".repeat(40)).is_empty());
        assert!(started.elapsed() < std::time::Duration::from_millis(50));
    }

    #[test]
    fn text_is_escaped_for_both() {
        let query = query("a.b (c)?", false).unwrap().unwrap();
        assert_eq!(query.server, r"/a\.b \(c\)\?/i");
        assert_eq!(matches(&query.pattern, "axb c, a.b (c)?"), [7..15]);
    }

    #[test]
    fn a_regex_goes_as_typed() {
        let query = query(r"deploy(ed)?\b", true).unwrap().unwrap();
        assert_eq!(query.server, r"/deploy(ed)?\b/i");
        assert_eq!(matches(&query.pattern, "Deployed deploys"), [0..8]);
    }

    #[test]
    fn slashes_go_as_x2f() {
        let query = query("https://example.com/a", false).unwrap().unwrap();
        assert_eq!(query.server, r"/https:\x2F\x2Fexample\.com\x2Fa/i");
        assert_eq!(
            matches(&query.pattern, "see https://example.com/a"),
            [4..25]
        );
        // Typed as a regex: escaped or not, and an escaped backslash kept.
        assert_eq!(query_server(r"a/b\/c\\d", true), r"/a\x2Fb\x2Fc\\d/i");
    }

    fn query_server(typed: &str, regex: bool) -> String {
        query(typed, regex).unwrap().unwrap().server
    }

    #[test]
    fn nothing_or_a_bad_regex() {
        assert!(query("  ", false).unwrap().is_none());
        assert!(query("(unclosed", true).is_err());
        // As text, it's fine.
        assert!(query("(unclosed", false).unwrap().is_some());
    }

    #[test]
    fn empty_matches_mark_nothing() {
        assert_eq!(ranges("x*", true, "axxb"), [1..3]);
    }

    fn bold() -> HighlightStyle {
        HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        }
    }

    fn marked() -> HighlightStyle {
        HighlightStyle {
            background_color: Some(Hsla::red()),
            ..Default::default()
        }
    }

    #[test]
    fn marks_are_cut_where_they_cross_styles() {
        // "hello world": "lo wo" marked across bold "world".
        let out = mark(vec![(6..11, bold())], &[3..8], marked());
        assert_eq!(
            out,
            [
                (3..6, marked()),
                (6..8, bold().highlight(marked())),
                (8..11, bold()),
            ]
        );
    }

    #[test]
    fn hidden_text_keeps_its_own_background() {
        let hidden = HighlightStyle {
            background_color: Some(Hsla::black()),
            ..Default::default()
        };
        assert_eq!(
            mark(vec![(0..5, hidden)], &[1..3], marked()),
            [(0..1, hidden), (1..3, hidden), (3..5, hidden),]
        );
    }

    #[test]
    fn clipped_to_a_word() {
        assert_eq!(clip(&[0..3, 5..9, 12..14], &(4..10)), [1..5]);
    }
}
