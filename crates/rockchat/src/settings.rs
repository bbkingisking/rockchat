//! What you can change about rockchat: light or dark, the text size,
//! whether to reduce motion, how times are written, syntax highlighting,
//! the key that sends, vim mode, and how it updates itself.
//!
//! The defaults come from a file that's part of the app
//! (`settings/default.yaml`, every setting documented). Yours are in
//! `settings.yaml` in rockchat's config folder (`~/Library/Application
//! Support/rockchat/` on macOS, `~/.config/rockchat/` on Linux), written from
//! that file: every setting with what it does, the ones you haven't changed
//! commented out with their default (so a later version's new default
//! reaches you). Made to be edited by hand too: it's read again whenever the
//! window comes to the front. It survives logging out, since nothing in it
//! is about the account.

use std::path::PathBuf;
use std::sync::LazyLock;

use gpui_kit::base::{ReduceMotionPreference, set_reduce_motion_preference};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Global, SharedString, Window, px};
use serde::{Deserialize, Serialize};

/// Light, dark, or whatever the OS uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

/// Whether to keep things still: animated emoji and pictures, and GPUI
/// Kit's transitions. `System` follows the OS's Reduce Motion setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReduceMotion {
    #[default]
    System,
    On,
    Off,
}

/// How times of day are written (see `clock`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TimeFormat {
    /// As the OS writes them.
    #[default]
    #[serde(rename = "system")]
    System,
    /// 2:05 PM
    #[serde(rename = "12h")]
    TwelveHour,
    /// 14:05
    #[serde(rename = "24h")]
    TwentyFourHour,
}

/// The key that sends what's in the composer. Shift+Enter is a new line
/// either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendWith {
    #[default]
    Enter,
    /// Cmd+Enter on macOS, Ctrl+Enter elsewhere; Enter is a new line.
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

/// How rockchat updates itself (see `updates/`). Either way an update is
/// installed in the background, and runs from the next start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Updates {
    /// Says when one is ready, with a Restart button.
    #[default]
    Notify,
    /// Says nothing until it runs.
    Quiet,
    /// Doesn't look, unless asked to.
    Off,
}

/// What closing the main window does (Ctrl+W, Cmd+W; on macOS its close
/// button too). The compositor's own close (Super+Shift+Q on sway) quits
/// either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Closing {
    /// rockchat goes on: to the tray on Linux (if there's one, and someone
    /// is logged in; else it quits), hidden on macOS.
    #[default]
    KeepRunning,
    /// rockchat quits.
    Quit,
}

/// The text sizes on offer, in pixels; everything else is laid out from it.
pub const FONT_SIZES: std::ops::RangeInclusive<u8> = 11..=20;

/// The settings in effect: the defaults, with the file's changes on top.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub appearance: Appearance,
    pub font_size: u8,
    pub reduce_motion: ReduceMotion,
    pub time_format: TimeFormat,
    /// Colour code blocks that name their language (see `code_highlight`).
    pub code_colors: bool,
    pub send_with: SendWith,
    pub vim_mode: bool,
    pub updates: Updates,
    pub closing: Closing,
}

impl Default for Settings {
    fn default() -> Self {
        DEFAULTS.clone()
    }
}

impl Global for Settings {}

/// Every setting's default, documented: the one place defaults come from,
/// and what your own file is written from.
const DEFAULT_FILE: &str = include_str!("../settings/default.yaml");

/// What a new `settings.yaml` starts as: only a comment saying what it is.
const INITIAL_FILE: &str = include_str!("../settings/initial.yaml");

/// The defaults, from [`DEFAULT_FILE`]. A test makes sure it names every
/// setting and parses, so this can't fail in a build that passed.
static DEFAULTS: LazyLock<Settings> = LazyLock::new(|| {
    let content: Changes = serde_saphyr::from_str(DEFAULT_FILE)
        .expect("the default settings parse (see the `defaults_are_complete` test)");
    content
        .complete()
        .expect("the default settings name every setting")
});

/// What `settings.yaml` holds: only what differs from the defaults, so the
/// file stays short, and a default changed in a later version still
/// arrives. A name the app doesn't know is an error (a typo shouldn't be
/// quietly ignored).
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Changes {
    #[serde(skip_serializing_if = "Option::is_none")]
    appearance: Option<Appearance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    font_size: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reduce_motion: Option<ReduceMotion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time_format: Option<TimeFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code_colors: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    send_with: Option<SendWith>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vim_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updates: Option<Updates>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closing: Option<Closing>,
}

impl Changes {
    fn of(settings: &Settings) -> Self {
        fn changed<T: PartialEq + Copy>(value: T, default: T) -> Option<T> {
            (value != default).then_some(value)
        }
        Self {
            appearance: changed(settings.appearance, DEFAULTS.appearance),
            font_size: changed(settings.font_size, DEFAULTS.font_size),
            reduce_motion: changed(settings.reduce_motion, DEFAULTS.reduce_motion),
            time_format: changed(settings.time_format, DEFAULTS.time_format),
            code_colors: changed(settings.code_colors, DEFAULTS.code_colors),
            send_with: changed(settings.send_with, DEFAULTS.send_with),
            vim_mode: changed(settings.vim_mode, DEFAULTS.vim_mode),
            updates: changed(settings.updates, DEFAULTS.updates),
            closing: changed(settings.closing, DEFAULTS.closing),
        }
    }

    fn applied(self) -> Settings {
        Settings {
            appearance: self.appearance.unwrap_or(DEFAULTS.appearance),
            font_size: self.font_size.unwrap_or(DEFAULTS.font_size),
            reduce_motion: self.reduce_motion.unwrap_or(DEFAULTS.reduce_motion),
            time_format: self.time_format.unwrap_or(DEFAULTS.time_format),
            code_colors: self.code_colors.unwrap_or(DEFAULTS.code_colors),
            send_with: self.send_with.unwrap_or(DEFAULTS.send_with),
            vim_mode: self.vim_mode.unwrap_or(DEFAULTS.vim_mode),
            updates: self.updates.unwrap_or(DEFAULTS.updates),
            closing: self.closing.unwrap_or(DEFAULTS.closing),
        }
        .checked()
    }

    /// Settings from a file that names every one (the defaults' file).
    fn complete(self) -> Option<Settings> {
        Some(Settings {
            appearance: self.appearance?,
            font_size: self.font_size?,
            reduce_motion: self.reduce_motion?,
            time_format: self.time_format?,
            code_colors: self.code_colors?,
            send_with: self.send_with?,
            vim_mode: self.vim_mode?,
            updates: self.updates?,
            closing: self.closing?,
        })
    }
}

/// Why the file couldn't be read, if it couldn't: shown in the settings
/// window. Meanwhile the last good settings (or the defaults) stay.
#[derive(Default)]
pub struct FileProblem(pub Option<SharedString>);

impl Global for FileProblem {}

/// Reads the settings at start. With no file yet, writes one, every
/// setting commented out, so there's always one to open and edit. A file
/// that reads fine but isn't as rockchat writes it (from an older version,
/// or missing a newer setting) is written afresh, keeping its settings.
pub fn load(cx: &mut App) {
    if let Some(path) = path()
        && !path.exists()
    {
        log::debug!("settings: no file yet, writing {}", path.display());
        Settings::default().save();
    }
    let (settings, problem) = match read() {
        Ok(settings) => (settings, None),
        Err(problem) => (Settings::default(), Some(problem)),
    };
    if problem.is_none()
        && let Some(path) = path()
        && std::fs::read_to_string(&path).is_ok_and(|text| text != settings.to_file())
    {
        log::debug!(
            "settings: writing {} afresh, every setting in it",
            path.display()
        );
        settings.save();
    }
    cx.set_global(settings);
    cx.set_global(FileProblem(problem));
}

/// Reads the file again (it may have been edited), applying any change.
/// Also follows the OS's Reduce Motion, if it's followed. For when the
/// window comes to the front.
pub fn reload(window: &mut Window, cx: &mut App) {
    match read() {
        Ok(settings) => {
            cx.set_global(FileProblem(None));
            if &settings != Settings::get(cx) {
                log::debug!("settings: the file changed, applying it");
                cx.set_global(settings);
                return apply(window, cx);
            }
        }
        Err(problem) => cx.set_global(FileProblem(Some(problem))),
    }
    apply_reduce_motion(cx);
}

/// The file's settings; the defaults if there's no file.
fn read() -> Result<Settings, SharedString> {
    let Some(path) = path() else {
        return Ok(Settings::default());
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings::default());
        }
        Err(error) => {
            log::warn!("couldn't read {}: {error}", path.display());
            return Err(format!("Couldn't read the file: {error}").into());
        }
    };
    parse(&text).map_err(|problem| {
        log::warn!("{} has a problem: {problem}", path.display());
        problem.into()
    })
}

/// The file's text as settings. Only comments (or nothing) means none
/// were changed.
fn parse(text: &str) -> Result<Settings, String> {
    let blank = text
        .lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'));
    if blank {
        return Ok(Settings::default());
    }
    serde_saphyr::from_str::<Changes>(text)
        .map(Changes::applied)
        .map_err(|error| {
            // "line 3 column 13: unknown variant `purple`, expected one of
            // ..." is what to show; the snippet that follows is for the log.
            let error = error.to_string();
            log::debug!("settings.yaml:\n{error}");
            let first = error.lines().next().unwrap_or_default();
            first.strip_prefix("error: ").unwrap_or(first).to_owned()
        })
}

impl Settings {
    /// Within what's on offer, whatever the file said.
    fn checked(mut self) -> Self {
        self.font_size = self.font_size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        self
    }

    /// The file's text for these settings: the header, then the default
    /// file's settings with what they do; those that differ with their value,
    /// the rest commented out.
    fn to_file(&self) -> String {
        let changes = match serde_saphyr::to_string(&Changes::of(self)) {
            Ok(yaml) => yaml,
            Err(error) => {
                log::warn!("couldn't write the settings as YAML: {error}");
                String::new()
            }
        };
        // Each changed setting's line, by its name.
        let changed: Vec<(&str, &str)> = changes
            .lines()
            .filter_map(|line| Some((line.split_once(':')?.0, line)))
            .collect();
        let mut text = INITIAL_FILE.to_owned();
        // The default file's own header is about itself: it's left out.
        let body = DEFAULT_FILE
            .split_once("\n\n")
            .map_or(DEFAULT_FILE, |(_, body)| body);
        for line in body.lines() {
            text.push('\n');
            let setting = (!line.starts_with(['#', ' ']))
                .then(|| line.split_once(':'))
                .flatten();
            match setting {
                Some((name, _)) => match changed.iter().find(|(key, _)| *key == name) {
                    Some((_, mine)) => text.push_str(mine),
                    None => {
                        text.push_str("# ");
                        text.push_str(line);
                    }
                },
                None => text.push_str(line),
            }
        }
        text.push('\n');
        text
    }

    fn save(&self) {
        let Some(path) = path() else { return };
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, self.to_file()));
        match written {
            Ok(()) => log::debug!("settings: saved to {}", path.display()),
            Err(error) => log::warn!("couldn't save the settings to {}: {error}", path.display()),
        }
    }

    /// The app's settings (the defaults until `main` loads them).
    pub fn get(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULTS)
    }

    /// The defaults, from the default settings file.
    pub fn defaults() -> &'static Self {
        &DEFAULTS
    }

    /// Changes the settings, saves them and shows the change.
    pub fn update(window: &mut Window, cx: &mut App, change: impl FnOnce(&mut Self)) {
        let mut settings = Self::get(cx).clone();
        change(&mut settings);
        let settings = settings.checked();
        if &settings == Self::get(cx) {
            return;
        }
        settings.save();
        // What rockchat wrote is good, whatever the file said before.
        cx.set_global(FileProblem(None));
        cx.set_global(settings);
        apply(window, cx);
    }
}

/// Opens `settings.yaml` in the OS's text editor (written first if it's
/// missing). Changes made there apply when rockchat comes to the front.
pub fn edit_file() {
    let Some(path) = path() else { return };
    if !path.exists() {
        Settings::default().save();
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
pub fn path() -> Option<PathBuf> {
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
    use super::*;

    #[test]
    fn defaults_are_complete() {
        let content: Changes = serde_saphyr::from_str(DEFAULT_FILE).unwrap();
        let defaults = content.complete().expect("every setting has a default");
        assert_eq!(
            defaults,
            defaults.clone().checked(),
            "defaults within range"
        );
        assert_eq!(&defaults, Settings::defaults());
    }

    #[test]
    fn every_setting_is_written_and_changes_read_back() {
        let file = Settings::default().to_file();
        assert!(file.starts_with(INITIAL_FILE), "{file}");
        assert!(file.contains("\n# appearance: system\n"), "{file}");
        assert!(file.contains("\n# closing: keep_running\n"), "{file}");
        // What each does, as the default file says it.
        assert!(file.contains("\n# Light or dark.\n"), "{file}");
        assert_eq!(parse(&file).unwrap(), Settings::default());
        assert_eq!(parse("").unwrap(), Settings::default());

        let mine = Settings {
            appearance: Appearance::Dark,
            reduce_motion: ReduceMotion::Off,
            time_format: TimeFormat::TwelveHour,
            send_with: SendWith::CmdOrCtrlEnter,
            ..Settings::default()
        };
        let file = mine.to_file();
        assert!(file.contains("\nappearance: dark\n"), "{file}");
        assert!(file.contains("\nreduce_motion:"), "{file}");
        assert!(file.contains("\n# font_size: 14\n"), "{file}");
        assert_eq!(parse(&file).unwrap(), mine);
        // Written again, the same: nothing to rewrite at start.
        assert_eq!(parse(&file).unwrap().to_file(), file);
        // As someone would type them by hand, unquoted.
        assert_eq!(
            parse("reduce_motion: off\n").unwrap().reduce_motion,
            ReduceMotion::Off
        );
        assert_eq!(
            parse("reduce_motion: on\n").unwrap().reduce_motion,
            ReduceMotion::On
        );
        assert_eq!(
            parse("time_format: 24h\n").unwrap().time_format,
            TimeFormat::TwentyFourHour
        );
        assert_eq!(
            parse("send_with: cmd_or_ctrl_enter\n").unwrap().send_with,
            SendWith::CmdOrCtrlEnter
        );
    }

    #[test]
    fn which_enter_sends() {
        // Plain, with Cmd or Ctrl, with Shift.
        let keys = [(false, false), (true, false), (false, true)];
        let sends = |with: SendWith| keys.map(|(secondary, shift)| with.sends(secondary, shift));
        assert_eq!(sends(SendWith::Enter), [true, true, false]);
        assert_eq!(sends(SendWith::CmdOrCtrlEnter), [false, true, false]);
    }

    #[test]
    fn odd_values_fall_back_and_typos_are_problems() {
        let settings = parse("font_size: 99\n").unwrap();
        assert_eq!(settings.font_size, *FONT_SIZES.end());
        assert_eq!(settings.appearance, Appearance::System);
        assert!(parse("fontsize: 12\n").is_err());
        assert!(parse("appearance: purple\n").is_err());
        assert_eq!(parse("updates: quiet\n").unwrap().updates, Updates::Quiet);
        assert!(parse("updates: sometimes\n").is_err());
        assert_eq!(parse("closing: quit\n").unwrap().closing, Closing::Quit);
        assert!(parse("closing: hide\n").is_err());
    }
}
