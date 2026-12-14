//! `rocketchat://` links (and the same on `https://go.rocket.chat/`), opened
//! from a browser or anywhere else: see `rocketchat_api::link` for what
//! they look like.
//!
//! How they arrive:
//! - macOS: the OS hands them to the running app (`Info.plist` declares the
//!   scheme). A bare binary (`cargo run`, the sandbox) gets none.
//! - Linux: as an argument, `rockchat <link>`, from the `.desktop` entry the
//!   RPM installs. A copy already running gets it from the new one, through
//!   the single-instance socket (`instance`). A plain binary has no entry,
//!   so its links go nowhere: said once at startup, nothing more.
//!
//! What they do: a room link opens its room, and an invite link joins its
//! room and opens it, once the room list is there (until then they wait, as
//! [`Pending`]: logged out, the login screen takes the link's server, and
//! says about the invite). Links for another server than the one logged in
//! to say so. A login handed back from the browser counts only while the
//! login screen waits for one from that server (single sign-on).

use gpui_kit::*;
use rocketchat_api::auth::Credentials;
use rocketchat_api::link::Link;

/// A link that came before there was a room list to open it in: at launch,
/// or while logged out. The workspace takes it once it has its rooms.
#[derive(Clone)]
pub struct Pending(pub Link);

impl Global for Pending {}

/// Takes the links the OS hands over (macOS), for [`open`]. Call before
/// the app runs: links that start it come before it has finished launching.
pub fn listen(app: &Application) -> async_channel::Receiver<String> {
    let (sender, receiver) = async_channel::unbounded();
    app.on_open_urls(move |urls| {
        for url in urls {
            _ = sender.send_blocking(url);
        }
    });
    receiver
}

/// Opens each link as it comes, for as long as the app runs.
pub fn open_as_they_come(links: async_channel::Receiver<String>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(link) = links.recv().await {
            cx.update(|cx| open(&link, cx));
        }
    })
    .detach();
}

/// The links in the command line: `rockchat <link>`, as a `.desktop`
/// entry's `Exec=rockchat %u` starts it.
#[cfg(target_os = "linux")]
pub fn in_arguments() -> Vec<String> {
    std::env::args()
        .skip(1)
        .filter(|argument| Link::parse(argument).is_some())
        .collect()
}

/// Does what a link asks, or says why not.
pub fn open(text: &str, cx: &mut App) {
    let Some(link) = Link::parse(text) else {
        log::warn!("links: not a Rocket.Chat link: {text}");
        return;
    };
    log::debug!("links: opening {link:?}");
    match &link {
        Link::Room { .. } | Link::Invite { .. } => {}
        Link::Login {
            server,
            user_id,
            token,
        } => {
            let credentials = Credentials {
                user_id: user_id.clone(),
                auth_token: token.clone(),
            };
            cx.activate(true);
            if !crate::login::single_sign_on_done(server, credentials, cx) {
                log::warn!(
                    "links: a login from the browser for {}, but none was asked for: ignored",
                    server.host
                );
            }
            return;
        }
        // SAML is licence-only on current servers: not for rockchat.
        Link::SamlLogin { .. } => return log::info!("links: SAML logins aren't supported"),
        Link::Other { action } => return log::info!("links: {action} links aren't supported"),
    }

    // Closed to the tray: the window comes back, and its workspace takes
    // the link once it has its rooms.
    #[cfg(target_os = "linux")]
    if crate::tray::hidden(cx) {
        cx.set_global(Pending(link));
        crate::tray::open(cx);
        return;
    }
    cx.activate(true);
    if crate::workspace::open_link(&link, cx) {
        return;
    }
    // No room list yet: logging in, or about to.
    if let Some(server) = link.server() {
        crate::login::link_for(server.url(), cx);
    }
    cx.set_global(Pending(link));
}

/// On Linux, says once at startup when no `.desktop` entry routes
/// `rocketchat://` links to this binary: the RPM's does, a hand-written one
/// may; a plain binary has none. Only about rockchat's own entry: what else
/// handles the links is none of its business. Reads the entries off the
/// main thread.
#[cfg(target_os = "linux")]
pub fn check_handler(cx: &App) {
    cx.background_spawn(async {
        let Ok(me) = std::env::current_exe().and_then(|exe| exe.canonicalize()) else {
            return;
        };
        match desktop::entry_for(&me) {
            Some(entry) => log::debug!("links: {} opens them here", entry.display()),
            None => log::warn!(
                "links: no .desktop entry opens rocketchat:// links with {}, so they won't \
                 reach it (the RPM installs one)",
                me.display()
            ),
        }
    })
    .detach();
}

/// Reading `.desktop` entries, as the XDG specs lay them out.
#[cfg(target_os = "linux")]
mod desktop {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    /// The scheme handler a `.desktop` entry claims for our links.
    const HANDLER: &str = "x-scheme-handler/rocketchat";

    /// The visible entry that opens `rocketchat://` links with `binary`, if
    /// any. Looks where the desktop does, in its order: an entry in an
    /// earlier folder hides one of the same name in a later one.
    pub fn entry_for(binary: &Path) -> Option<PathBuf> {
        entry_in(&folders(), binary)
    }

    /// [`entry_for`] in the given `applications` folders, most important first.
    fn entry_in(folders: &[PathBuf], binary: &Path) -> Option<PathBuf> {
        let mut seen = HashSet::new();
        for folder in folders {
            let Ok(files) = std::fs::read_dir(folder) else {
                continue;
            };
            let mut files: Vec<PathBuf> = files.flatten().map(|file| file.path()).collect();
            files.sort();
            for file in files {
                if file
                    .extension()
                    .is_none_or(|extension| extension != "desktop")
                {
                    continue;
                }
                let Some(name) = file.file_name().map(|name| name.to_owned()) else {
                    continue;
                };
                if !seen.insert(name) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&file) else {
                    continue;
                };
                if let Some(program) = handler_program(&text)
                    && resolve(&program).is_some_and(|program| program == binary)
                {
                    return Some(file);
                }
            }
        }
        None
    }

    /// The `applications` folders, most important first:
    /// `$XDG_DATA_HOME`, then each of `$XDG_DATA_DIRS`.
    fn folders() -> Vec<PathBuf> {
        let var = |name| {
            std::env::var(name)
                .ok()
                .filter(|value: &String| !value.is_empty())
        };
        let home = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".local/share")));
        let others = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        home.into_iter()
            .chain(
                others
                    .split(':')
                    .filter(|dir| !dir.is_empty())
                    .map(PathBuf::from),
            )
            .map(|dir| dir.join("applications"))
            .collect()
    }

    /// The program an entry runs, if the entry claims our links and isn't
    /// hidden: the first word of `Exec`, past an `env VAR=...` prefix.
    pub fn handler_program(text: &str) -> Option<String> {
        let mut in_entry = false;
        let (mut exec, mut claims, mut hidden) = (None, false, false);
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_entry = line == "[Desktop Entry]";
                continue;
            }
            if !in_entry {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "Exec" => exec = Some(value.trim().to_owned()),
                "MimeType" => claims = value.split(';').any(|kind| kind.trim() == HANDLER),
                "Hidden" => hidden = value.trim() == "true",
                _ => {}
            }
        }
        if !claims || hidden {
            return None;
        }
        let exec = exec?;
        let mut words = exec.split_whitespace().map(|word| word.trim_matches('"'));
        let mut program = words.next()?;
        if program == "env" || program.ends_with("/env") {
            program = words.find(|word| !word.contains('='))?;
        }
        Some(program.to_owned())
    }

    /// Where `program` is, as the desktop would run it: a path as it is, a
    /// bare name from `PATH`; with links followed.
    fn resolve(program: &str) -> Option<PathBuf> {
        if program.contains('/') {
            return Path::new(program).canonicalize().ok();
        }
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())?
            .canonicalize()
            .ok()
    }

    #[cfg(test)]
    mod tests {
        use super::{entry_in, handler_program};
        use std::path::PathBuf;

        #[test]
        fn finds_the_entry_that_runs_this_binary() {
            let root =
                std::env::temp_dir().join(format!("rockchat-desktop-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&root);
            let (home, system) = (root.join("home"), root.join("system"));
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&system).unwrap();
            // The test binary stands in for rockchat.
            let me = std::env::current_exe().unwrap().canonicalize().unwrap();
            let entry = |exec: &str, extra: &str| {
                format!(
                    "[Desktop Entry]\nExec={exec} %u\nMimeType=x-scheme-handler/rocketchat;\n{extra}"
                )
            };
            let folders: Vec<PathBuf> = vec![home.clone(), system.clone()];

            // Nothing yet.
            assert_eq!(entry_in(&folders, &me), None);

            // A system entry for this binary...
            std::fs::write(
                system.join("rockchat.desktop"),
                entry(&me.to_string_lossy(), ""),
            )
            .unwrap();
            assert_eq!(
                entry_in(&folders, &me),
                Some(system.join("rockchat.desktop"))
            );

            // ...deleted by a user's entry of the same name, Hidden.
            std::fs::write(home.join("rockchat.desktop"), entry("x", "Hidden=true\n")).unwrap();
            assert_eq!(entry_in(&folders, &me), None);

            // A hand-written one, for another binary, doesn't count...
            std::fs::write(home.join("other.desktop"), entry("/usr/bin/true", "")).unwrap();
            assert_eq!(entry_in(&folders, &me), None);
            // ...one for this binary does.
            std::fs::write(home.join("mine.desktop"), entry(&me.to_string_lossy(), "")).unwrap();
            assert_eq!(entry_in(&folders, &me), Some(home.join("mine.desktop")));

            _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn the_rpms_entry() {
            let text = include_str!("../linux/rockchat.desktop");

            assert_eq!(handler_program(text).as_deref(), Some("rockchat"));
        }

        #[test]
        fn a_hand_written_one() {
            let text = "[Desktop Entry]\nType=Application\n\
                        Exec=env RUST_LOG=rockchat=debug \"/home/me/rockchat-0.3.1/rockchat\" %u\n\
                        MimeType=text/plain;x-scheme-handler/rocketchat;\n";

            assert_eq!(
                handler_program(text).as_deref(),
                Some("/home/me/rockchat-0.3.1/rockchat")
            );
        }

        #[test]
        fn not_ours() {
            // Doesn't claim the links.
            assert_eq!(handler_program("[Desktop Entry]\nExec=rockchat\n"), None);
            // Hidden: deleted, as far as the desktop is concerned.
            let hidden = "[Desktop Entry]\nExec=rockchat %u\n\
                          MimeType=x-scheme-handler/rocketchat;\nHidden=true\n";
            assert_eq!(handler_program(hidden), None);
            // Keys of another group don't count.
            let action = "[Desktop Entry]\nExec=other\n\
                          [Desktop Action new]\nMimeType=x-scheme-handler/rocketchat;\n";
            assert_eq!(handler_program(action), None);
        }
    }
}
