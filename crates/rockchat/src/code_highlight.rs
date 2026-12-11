//! Colours for code blocks that name their language (```` ```py ````).
//!
//! The server only says which language a block is in; the colouring is ours.
//! syntect, with bat's collection of language definitions (from `two-face`),
//! tells what each stretch of the code is: a keyword, a string, a comment.
//! syntect calls those TextMate scopes (`keyword.control.python`,
//! `string.quoted.double`); [`name_of`] turns them into the few names the
//! theme has colours for (`keyword`, `string`), so code follows the app's
//! theme, light or dark, rather than a syntect colour scheme.
//!
//! The names are worked out once per block and kept ([`highlights`]): the
//! timeline is drawn many times a second while it scrolls.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

/// What each stretch of a block is, by byte range: in order, not overlapping,
/// and only the stretches that get a colour.
pub type Highlights = Vec<(Range<usize>, &'static str)>;

/// The language definitions. Unpacking them takes tens of milliseconds, so
/// it's done on the first block with a language, and only once.
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(|| {
    log::debug!("code highlighting: loading the language definitions");
    two_face::syntax::extra_newlines()
});

/// Blocks already worked out, by language and code.
static KNOWN: LazyLock<Mutex<HashMap<Block, Arc<Highlights>>>> = LazyLock::new(Default::default);

/// A block, as [`KNOWN`] tells them apart: its language and its code.
type Block = (String, String);

/// What each stretch of `code` is, for a block marked as `language`. Empty for
/// a language we don't know, which then shows as plain text.
pub fn highlights(language: &str, code: &str) -> Arc<Highlights> {
    let key = (language.to_owned(), code.to_owned());
    if let Some(known) = KNOWN.lock().unwrap().get(&key) {
        return known.clone();
    }
    let found = match find_syntax(language) {
        Some(syntax) => {
            log::debug!(
                "code highlighting: {} bytes of {language} as {}",
                code.len(),
                syntax.name
            );
            parse(syntax, code)
        }
        None => {
            log::debug!("code highlighting: no language called {language:?}");
            Highlights::new()
        }
    };
    let found = Arc::new(found);
    KNOWN.lock().unwrap().insert(key, found.clone());
    found
}

/// The proper name of a language a code block names (`py`: "Python"), or
/// nothing if we don't know it.
pub fn language_name(language: &str) -> Option<&'static str> {
    find_syntax(language).map(|syntax| syntax.name.as_str())
}

/// The definition for what a code block calls its language. syntect knows
/// languages by file extension (`py`, `rs`, `sh`) and by name, any case
/// (`python`, `Rust`), which covers what people write after ```.
fn find_syntax(language: &str) -> Option<&'static SyntaxReference> {
    SYNTAXES
        .find_syntax_by_token(language)
        .filter(|syntax| syntax.name != "Plain Text")
}

/// Runs syntect over `code`, line by line, keeping the stretches that have
/// a name.
fn parse(syntax: &SyntaxReference, code: &str) -> Highlights {
    let mut state = ParseState::new(syntax);
    let mut scopes = ScopeStack::new();
    let mut highlights = Highlights::new();
    let mut offset = 0;
    for line in LinesWithEndings::from(code) {
        // A line syntect can't parse is left plain; the next one carries on
        // from where this one started.
        if let Ok(changes) = state.parse_line(line, &SYNTAXES) {
            // `changes` says, at each position in the line, how the scopes
            // change there; the text between two positions has the scopes
            // as they were after the first.
            let mut from = 0;
            for (at, change) in changes {
                add(&mut highlights, offset + from..offset + at, &scopes);
                let _ = scopes.apply(&change);
                from = at;
            }
            add(&mut highlights, offset + from..offset + line.len(), &scopes);
        }
        offset += line.len();
    }
    highlights
}

/// Adds `range` under the name of its innermost scope that has one, joining
/// it to the stretch before when that has the same name.
fn add(highlights: &mut Highlights, range: Range<usize>, scopes: &ScopeStack) {
    if range.is_empty() {
        return;
    }
    let Some(name) = scopes
        .as_slice()
        .iter()
        .rev()
        .find_map(|scope| name_of(*scope))
    else {
        return;
    };
    match highlights.last_mut() {
        Some((last, last_name)) if last.end == range.start && *last_name == name => {
            last.end = range.end;
        }
        _ => highlights.push((range, name)),
    }
}

/// The theme's name for a TextMate scope, or nothing: then the scope around
/// it decides (the quotes of a string are inside `string`, and colour as it).
fn name_of(scope: Scope) -> Option<&'static str> {
    let scope = scope.build_string();
    // `scope` is `prefix` or starts with `prefix.`.
    let is = |prefix: &str| {
        scope
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    if is("punctuation.definition.string") || is("punctuation.definition.comment") {
        return None;
    }
    let name = if is("comment.line.documentation") || is("comment.block.documentation") {
        "comment.doc"
    } else if is("comment") {
        "comment"
    } else if is("constant.character.escape") {
        "string.escape"
    } else if is("string.regexp") {
        "string.regex"
    } else if is("string") {
        "string"
    } else if is("constant.numeric") {
        "number"
    } else if is("constant.language.boolean") {
        "boolean"
    } else if is("constant") || is("support.constant") {
        "constant"
    } else if is("keyword.operator") {
        "operator"
    } else if is("keyword") || is("storage") {
        "keyword"
    } else if is("entity.name.function") || is("support.function") || is("variable.function") {
        "function"
    } else if is("entity.name.type")
        || is("entity.name.class")
        || is("entity.other.inherited-class")
        || is("support.type")
        || is("support.class")
    {
        "type"
    } else if is("entity.name.tag") {
        "tag"
    } else if is("entity.other.attribute-name") {
        "attribute"
    } else if is("variable.language") {
        "variable.special"
    } else if is("variable.parameter") {
        "variable"
    } else if is("entity.name.section") || is("markup.heading") {
        "title"
    } else if is("punctuation") {
        "punctuation"
    } else {
        return None;
    };
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::{highlights, language_name};

    /// The names `code`'s stretches got, with their text.
    fn named<'a>(language: &str, code: &'a str) -> Vec<(&'a str, &'static str)> {
        highlights(language, code)
            .iter()
            .map(|(range, name)| (&code[range.clone()], *name))
            .collect()
    }

    #[test]
    fn python_by_extension() {
        let found = named(
            "py",
            "def greet(name):\n    return \"hi \" + name  # say hi\n",
        );
        assert!(found.contains(&("def", "keyword")), "{found:?}");
        assert!(found.contains(&("greet", "function")), "{found:?}");
        assert!(found.contains(&("return", "keyword")), "{found:?}");
        // The quotes colour as the string.
        assert!(found.contains(&("\"hi \"", "string")), "{found:?}");
        assert!(
            found
                .iter()
                .any(|(text, name)| *name == "comment" && text.contains("say hi"))
        );
    }

    #[test]
    fn languages_by_name_in_any_case() {
        assert!(!highlights("Rust", "fn main() {}").is_empty());
        assert!(!highlights("python", "x = 1").is_empty());
    }

    #[test]
    fn proper_names() {
        assert_eq!(language_name("py"), Some("Python"));
        assert_eq!(language_name("RUST"), Some("Rust"));
        assert_eq!(language_name("no-such-language"), None);
    }

    #[test]
    fn unknown_languages_stay_plain() {
        assert!(highlights("no-such-language", "fn main() {}").is_empty());
        assert!(highlights("text", "fn main() {}").is_empty());
    }

    #[test]
    fn stretches_are_in_order_and_apart() {
        let found = highlights("rust", "fn main() {\n    println!(\"{}\", 1 + 2);\n}\n");
        for pair in found.windows(2) {
            assert!(pair[0].0.end <= pair[1].0.start, "{found:?}");
        }
    }
}
