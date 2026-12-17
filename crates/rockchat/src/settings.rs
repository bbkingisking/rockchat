//! What you can change about rockchat: light or dark, the text size,
//! whether to reduce motion, how times are written, syntax highlighting,
//! the key that sends, vim mode, and how it updates itself.
//!
//! [`Settings`] is the one place a setting is declared: its default, its
//! range, and what it does. `lucille-settings` keeps them in
//! `settings.yaml`, in rockchat's config folder (`~/Library/Application
//! Support/rockchat/` on macOS, `~/.config/rockchat/` on Linux): every
//! setting with what it does, the ones you haven't changed commented out
//! with their default (so a later version's new default reaches you). The
//! doc comments on the settings and their choices are what the file says, so
//! they're written for whoever edits it.
//!
//! Made to be edited by hand too: it's read again whenever the window comes
//! to the front. A file with a mistake in it isn't used, nor written over,
//! until it's fixed. It survives logging out, since nothing in it is about
//! the account.

use std::path::PathBuf;
use std::sync::LazyLock;

use gpui_kit::base::{ReduceMotionPreference, set_reduce_motion_preference};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, AppContext as _, Entity, Global, Window, px};
use lucille_settings::{Error, SettingChoice, Store};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, SettingChoice)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// follow the OS
    System,
    /// always light
    Light,
    /// always dark
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, SettingChoice)]
#[serde(rename_all = "lowercase")]
pub enum ReduceMotion {
    /// follow the OS's Reduce motion setting
    System,
    /// always still
    On,
    /// always moving
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, SettingChoice)]
pub enum TimeFormat {
    /// as the OS writes them
    #[serde(rename = "system")]
    System,
    /// 2:05 PM
    #[serde(rename = "12h")]
    TwelveHour,
    /// 14:05
    #[serde(rename = "24h")]
    TwentyFourHour,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, SettingChoice)]
#[serde(rename_all = "snake_case")]
pub enum SendWith {
    /// Enter
    Enter,
    /// Cmd+Enter (macOS) or Ctrl+Enter (Linux); Enter starts a new line
    CmdOrCtrlEnter,
}

impl SendWith {
    /// Whether Enter, pressed with these, sends. (`secondary`: Cmd on
    /// macOS, Ctrl elsewhere.)
    pub fn sends(self, secondary: bool, shift: bool) -> bool {
        match self {
            SendWith::Enter => !shift,
            SendWith::CmdOrCtrlEnter => secondary,
        }
    }
}

// See `updates/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, SettingChoice)]
#[serde(rename_all = "lowercase")]
pub enum Updates {
    /// install them in the background, and say when one is ready to restart into
    Notify,
    /// install them in the background, and say nothing: the new version runs from the next start
    Quiet,
    /// don't look, except when you choose Check for Updates
    Off,
}

// Ctrl+W, Cmd+W; on macOS the window's close button too. The compositor's
// own close (Super+Shift+Q on sway) quits either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, SettingChoice)]
#[serde(rename_all = "snake_case")]
pub enum Closing {
    // To the tray only if there's one and someone is logged in; else it quits.
    /// runs in the background and stays in tray (Linux) or Dock (macOS)
    KeepRunning,
    /// rockchat quits
    Quit,
}

/// The settings in effect: the defaults, with the file's changes on top.
/// The file has them in this order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, lucille_settings::Settings)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Light or dark.
    #[setting(default = Appearance::System)]
    pub appearance: Appearance,

    /// The text size in pixels; spacing, bubbles and icons are laid out from it.
    #[setting(default = 14, range = 11..=20)]
    pub font_size: u8,

    /// Keep things still: animated emoji and pictures, and transitions.
    #[setting(default = ReduceMotion::System)]
    pub reduce_motion: ReduceMotion,

    /// How times are written.
    #[setting(default = TimeFormat::System)]
    pub time_format: TimeFormat,

    /// Syntax highlighting for code blocks that name their language (```py): true or false.
    /// Off by default, since working out the colors takes a moment for each language.
    #[setting(default = false)]
    pub code_colors: bool,

    /// The key that sends a message. Shift+Enter always starts a new line.
    #[setting(default = SendWith::Enter)]
    pub send_with: SendWith,

    /// Vim keys outside the composer; ? lists them: true or false.
    #[setting(default = false)]
    pub vim_mode: bool,

    /// Handling automatic updates.
    #[setting(default = Updates::Notify)]
    pub updates: Updates,

    /// What closing the main window does.
    #[setting(default = Closing::KeepRunning)]
    pub closing: Closing,
}

/// The text sizes on offer, in pixels; everything else is laid out from it.
pub const FONT_SIZES: std::ops::RangeInclusive<u8> = match Settings::FONT_SIZE.bounds {
    Some((smallest, biggest)) => smallest..=biggest,
    None => panic!("the text size has a range"),
};

static DEFAULTS: LazyLock<Settings> = LazyLock::new(Settings::default);

/// The settings and their file, shared by the whole app: observe it to hear
/// of changes.
struct Shared(Entity<Store<Settings>>);

impl Global for Shared {}

/// Reads the settings at start. The file is written if it's missing, or
/// isn't as this version writes it (say, without a newer setting).
pub fn load(cx: &mut App) {
    let path = path().unwrap_or_else(|| {
        // No home folder: they last until the machine's temp folder is cleared.
        log::warn!("settings: no config folder, keeping them in the temp folder");
        std::env::temp_dir().join("rockchat/settings.yaml")
    });
    log::debug!("settings: reading {}", path.display());
    let store = Store::<Settings>::open(path)
        .expect("the settings' declarations are sound (see the `defaults_are_sound` test)");
    if let Some(problem) = store.problem() {
        log::warn!("settings: {problem}");
    }
    let store = cx.new(|_| store);
    cx.set_global(Shared(store));
}

/// The settings' store, to observe. Only once they're loaded.
pub fn store(cx: &App) -> Entity<Store<Settings>> {
    cx.global::<Shared>().0.clone()
}

/// Why the file can't be used, if it can't: its first line, as what follows
/// is a snippet of the file (that's in the log). Meanwhile the last good
/// settings (or the defaults) stay.
pub fn problem(cx: &App) -> Option<String> {
    let store = cx.try_global::<Shared>()?.0.read(cx);
    Some(first_line(store.problem()?))
}

fn first_line(problem: &str) -> String {
    let line = problem.lines().next().unwrap_or_default();
    let line = line.strip_prefix("Invalid settings: ").unwrap_or(line);
    line.strip_prefix("error: ").unwrap_or(line).to_owned()
}

/// Does something to the store. Tells whoever observes it, and shows the
/// settings, only if something came of it.
fn edit(
    window: &mut Window,
    cx: &mut App,
    operation: impl FnOnce(&mut Store<Settings>) -> Result<(), Error>,
) {
    let changed = store(cx).update(cx, |store, cx| {
        let before = store.get().clone();
        let problem_before = store.problem().map(str::to_owned);
        if let Err(error) = operation(store)
            && problem_before.as_deref() != store.problem()
        {
            log::warn!("settings: {error}");
        }
        let changed = store.get() != &before;
        if changed || store.problem() != problem_before.as_deref() {
            cx.notify();
        }
        changed
    });
    if changed {
        log::debug!("settings: changed, applying them");
        apply(window, cx);
    }
}

/// Reads the file again (it may have been edited), applying any change.
/// Also follows the OS's Reduce Motion, if it's followed. For when the
/// window comes to the front.
pub fn reload(window: &mut Window, cx: &mut App) {
    edit(window, cx, Store::reload);
    apply_reduce_motion(cx);
}

impl Settings {
    /// The app's settings (the defaults until they're loaded).
    pub fn get(cx: &App) -> &Self {
        match cx.try_global::<Shared>() {
            Some(shared) => shared.0.read(cx).get(),
            None => &DEFAULTS,
        }
    }

    pub fn defaults() -> &'static Self {
        &DEFAULTS
    }

    /// Changes the settings, saves them and shows the change. Not while the
    /// file has a problem: it'd be written over.
    pub fn update(window: &mut Window, cx: &mut App, change: impl FnOnce(&mut Self)) {
        edit(window, cx, |store| store.update(change));
    }
}

/// Opens `settings.yaml` in the OS's text editor (written first if it's
/// missing). Changes made there apply when rockchat comes to the front.
pub fn edit_file(window: &mut Window, cx: &mut App) {
    let path = store(cx).read(cx).path().to_owned();
    if !path.exists() {
        Settings::update(window, cx, |_| {});
    }
    open_in_editor(&path);
}

/// The OS's text editor: `open -t` on macOS (TextEdit, or whichever editor
/// is set for plain text), `xdg-open` on Linux, the default app elsewhere.
fn open_in_editor(path: &std::path::Path) {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("open");
        command.arg("-t");
        command
    } else if cfg!(target_os = "windows") {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "start", ""]);
        command
    } else {
        std::process::Command::new("xdg-open")
    };
    match command.arg(path).spawn() {
        Ok(_) => log::debug!("settings: opened {} in the editor", path.display()),
        Err(error) => log::warn!("couldn't open {}: {error}", path.display()),
    }
}

/// `settings.yaml` in rockchat's config folder.
fn path() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("settings.yaml"))
}

pub fn apply(window: &mut Window, cx: &mut App) {
    let settings = Settings::get(cx).clone();
    let mode = match settings.appearance {
        Appearance::System => window.appearance().into(),
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| theme.font_size = px(settings.font_size.into()));
    apply_reduce_motion(cx);
    // Changed in one window (the settings'), seen in all.
    cx.refresh_windows();
}

/// Tells GPUI whether to reduce motion. With `System`, GPUI Kit reads the
/// OS's setting: macOS's Reduce motion, Windows' Animation effects, or on
/// Linux the desktop portal's reduced-motion setting (GNOME's and KDE's
/// animation switches). Linux is followed live; macOS and Windows only
/// when asked, so this runs again whenever the window comes to the front.
pub fn apply_reduce_motion(cx: &mut App) {
    let preference = match Settings::get(cx).reduce_motion {
        ReduceMotion::System => ReduceMotionPreference::System,
        ReduceMotion::On => ReduceMotionPreference::Reduce,
        ReduceMotion::Off => ReduceMotionPreference::Allow,
    };
    let before = cx.reduce_motion();
    set_reduce_motion_preference(preference, cx);
    if cx.reduce_motion() != before {
        log::debug!(
            "reducing motion: {} ({preference:?})",
            if cx.reduce_motion() { "yes" } else { "no" }
        );
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use lucille_settings::Settings as _;

    use super::*;

    /// A store on a file with `text` in it.
    fn open(text: &str) -> (Store<Settings>, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("settings.yaml");
        std::fs::write(&path, text).unwrap();
        (Store::open(path).unwrap(), folder)
    }

    fn file(store: &Store<Settings>) -> String {
        std::fs::read_to_string(store.path()).unwrap()
    }

    #[test]
    fn defaults_are_sound() {
        let text = Settings::defaults_yaml().unwrap();
        assert!(text.starts_with("# Light or dark.\n#   system: follow the OS\n"));
        assert_eq!(FONT_SIZES, 11..=20);
    }

    /// Settings written before `lucille-settings` kept the file still count.
    #[test]
    fn files_so_far_are_read() {
        let (store, _folder) = open(
            "appearance: dark\nfont_size: 16\nreduce_motion: off\ntime_format: 24h\n\
             code_colors: true\nsend_with: cmd_or_ctrl_enter\nvim_mode: true\n\
             updates: quiet\nclosing: quit\n",
        );
        assert_eq!(store.problem(), None);
        let mine = Settings {
            appearance: Appearance::Dark,
            font_size: 16,
            reduce_motion: ReduceMotion::Off,
            time_format: TimeFormat::TwentyFourHour,
            code_colors: true,
            send_with: SendWith::CmdOrCtrlEnter,
            vim_mode: true,
            updates: Updates::Quiet,
            closing: Closing::Quit,
        };
        assert_eq!(store.get(), &mine);
        // Written afresh, and the same again from that.
        let (again, _folder) = open(&file(&store));
        assert_eq!(again.get(), &mine);
        assert_eq!(file(&again), file(&store));
    }

    #[test]
    fn a_mistake_is_told_and_left_alone() {
        for (text, why) in [
            ("font_size: 99\n", "font_size must be between 11 and 20"),
            ("fontsize: 12\n", "unknown key fontsize"),
            (
                "closing: hide\n",
                "closing: unknown variant `hide`, expected `keep_running` or `quit`",
            ),
            ("font_size: [\n", "line 1 column 12: unclosed bracket '['"),
        ] {
            let (mut store, _folder) = open(text);
            assert_eq!(first_line(store.problem().unwrap()), why);
            assert_eq!(store.get(), Settings::defaults());
            assert!(store.update(|settings| settings.vim_mode = true).is_err());
            assert_eq!(file(&store), text);
        }
    }

    #[test]
    fn which_enter_sends() {
        // Plain, with Cmd or Ctrl, with Shift.
        let keys = [(false, false), (true, false), (false, true)];
        let sends = |with: SendWith| keys.map(|(secondary, shift)| with.sends(secondary, shift));
        assert_eq!(sends(SendWith::Enter), [true, true, false]);
        assert_eq!(sends(SendWith::CmdOrCtrlEnter), [false, true, false]);
    }
}
