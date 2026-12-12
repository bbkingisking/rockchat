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
//!
//! Never on the main thread: the first block in a language compiles that
//! language's patterns, a tenth of a second or more, and a long block takes
//! a while too. A block is drawn plain until its colours are worked out, on
//! a thread of its own; then the windows are drawn again (see [`init`]).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use gpui_kit::App;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

/// What each stretch of a block is, by byte range: in order, not overlapping,
/// and only the stretches that get a colour.
pub type Highlights = Vec<(Range<usize>, &'static str)>;

/// The language definitions, once loaded: by [`warm_up`] or the first
/// block's colouring, both off the main thread. Unpacking them takes tens
/// of milliseconds (several times that in a debug build).
static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();

/// The language definitions, loading them if no one has yet. Not for the
/// main thread.
fn syntaxes() -> &'static SyntaxSet {
    SYNTAXES.get_or_init(|| {
        let started = std::time::Instant::now();
        let syntaxes = two_face::syntax::extra_newlines();
        log::debug!(
            "code highlighting: loaded the language definitions in {:?}",
            started.elapsed()
        );
        syntaxes
    })
}

/// Loads the language definitions; for a background thread, so they're
/// ready by the first block.
pub fn warm_up() {
    syntaxes();
}

/// Blocks worked out (`Some`) or being worked out (`None`), by a hash of
/// their language and code (not the code itself, which would be copied
/// each time a block is drawn), with the code's length as a check.
static KNOWN: LazyLock<Mutex<HashMap<u64, Known>>> = LazyLock::new(Default::default);

/// A block in [`KNOWN`]: its code's length, and its stretches once done.
type Known = (usize, Option<Arc<Highlights>>);

/// The most blocks kept: past this, [`KNOWN`] starts afresh (the blocks on
/// screen are worked out again, plain meanwhile). A long session, or many
/// logins, would otherwise keep every block ever seen.
const MOST_KNOWN: usize = 500;

/// A block to work out: its key in [`KNOWN`], language and code.
type Block = (u64, String, String);

/// Where blocks go to be worked out: one thread, one block at a time.
static WORKER: OnceLock<Mutex<mpsc::Sender<Block>>> = OnceLock::new();

/// Where the worker says a block is done; [`init`] listens.
static DONE: OnceLock<async_channel::Sender<()>> = OnceLock::new();

/// Once at startup: draws the windows again whenever blocks get their
/// colours (several at once, once).
pub fn init(cx: &mut App) {
    let (done, finished) = async_channel::unbounded();
    _ = DONE.set(done);
    cx.spawn(async move |cx| {
        while finished.recv().await.is_ok() {
            while finished.try_recv().is_ok() {}
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

/// What each stretch of `code` is, for a block marked as `language`; empty
/// for a language we don't know, which then shows as plain text. `None`
/// until worked out: the block is handed to the worker the first time it's
/// asked for, and shows plain until then.
pub fn highlights(language: &str, code: &str) -> Option<Arc<Highlights>> {
    let key = key(language, code);
    let mut known = KNOWN.lock().unwrap();
    match known.get(&key) {
        // The length differing means another block with the same hash: its
        // stretches wouldn't fit this one. Taken as unknown, and replaced.
        Some((length, found)) if *length == code.len() => return found.clone(),
        _ => {}
    }
    if known.len() >= MOST_KNOWN {
        log::debug!(
            "code highlighting: {} blocks known, starting afresh",
            known.len()
        );
        known.clear();
    }
    known.insert(key, (code.len(), None));
    drop(known);
    let worker = WORKER.get_or_init(|| Mutex::new(start_worker()));
    _ = worker
        .lock()
        .unwrap()
        .send((key, language.to_owned(), code.to_owned()));
    None
}

/// A block's key in [`KNOWN`].
fn key(language: &str, code: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (language, code).hash(&mut hasher);
    hasher.finish()
}

/// The thread that works blocks out, as they come.
fn start_worker() -> mpsc::Sender<Block> {
    let (send, blocks) = mpsc::channel::<Block>();
    let started = std::thread::Builder::new()
        .name("code highlighting".to_owned())
        .spawn(move || {
            for (key, language, code) in blocks {
                // A panic in syntect leaves this one block plain, rather
                // than ending the thread and every block after it with it.
                // No lock is held meanwhile, so none is left poisoned.
                let worked_out = std::panic::catch_unwind(|| work_out(&language, &code));
                let found = Arc::new(worked_out.unwrap_or_else(|_| {
                    log::warn!(
                        "code highlighting: panicked on {} bytes of {language}; shown plain",
                        code.len()
                    );
                    Highlights::new()
                }));
                KNOWN.lock().unwrap().insert(key, (code.len(), Some(found)));
                if let Some(done) = DONE.get() {
                    _ = done.try_send(());
                }
            }
        });
    if let Err(error) = started {
        // Code then stays plain; nothing else is lost.
        log::warn!("code highlighting: couldn't start its thread: {error}");
    }
    send
}

/// What each stretch of `code` is, worked out here and now. Not for the
/// main thread.
fn work_out(language: &str, code: &str) -> Highlights {
    match find_syntax(language) {
        Some(syntax) => {
            let started = std::time::Instant::now();
            let found = parse(syntax, code);
            log::debug!(
                "code highlighting: {} bytes of {language} as {}, in {:?}",
                code.len(),
                syntax.name,
                started.elapsed()
            );
            found
        }
        None => {
            log::debug!("code highlighting: no language called {language:?}");
            Highlights::new()
        }
    }
}

/// The definition for what a code block calls its language. syntect knows
/// languages by file extension (`py`, `rs`, `sh`) and by name, any case
/// (`python`, `Rust`), which covers what people write after ```.
fn find_syntax(language: &str) -> Option<&'static SyntaxReference> {
    syntaxes()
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
        if let Ok(changes) = state.parse_line(line, syntaxes()) {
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
    use super::work_out;

    /// The names `code`'s stretches got, with their text.
    fn named<'a>(language: &str, code: &'a str) -> Vec<(&'a str, &'static str)> {
        work_out(language, code)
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
        assert!(!work_out("Rust", "fn main() {}").is_empty());
        assert!(!work_out("python", "x = 1").is_empty());
    }

    #[test]
    fn unknown_languages_stay_plain() {
        assert!(work_out("no-such-language", "fn main() {}").is_empty());
        assert!(work_out("text", "fn main() {}").is_empty());
    }

    #[test]
    fn stretches_are_in_order_and_apart() {
        let found = work_out("rust", "fn main() {\n    println!(\"{}\", 1 + 2);\n}\n");
        for pair in found.windows(2) {
            assert!(pair[0].0.end <= pair[1].0.start, "{found:?}");
        }
    }
}
