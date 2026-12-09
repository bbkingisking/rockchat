//! What you can change about rochat: light or dark, the text size, and
//! whether to reduce motion.
//! Kept in a small file in the user's config folder
//! (`~/Library/Application Support/rochat/settings.json` on macOS). It
//! survives logging out, since nothing in it is about the account.

use std::path::PathBuf;

use gpui_kit::base::{ReduceMotionPreference, set_reduce_motion_preference};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Global, Window, px};
use serde::{Deserialize, Serialize};

use crate::room_list::Filter;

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

/// The text sizes on offer, in pixels; everything else is laid out from it.
pub const FONT_SIZES: std::ops::RangeInclusive<u8> = 11..=20;
/// The theme files' own size.
pub const DEFAULT_FONT_SIZE: u8 = 14;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub appearance: Appearance,
    pub font_size: u8,
    pub reduce_motion: ReduceMotion,
    /// The sidebar's tab when the app was last used, to open on it again.
    pub sidebar_tab: Filter,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: Appearance::System,
            font_size: DEFAULT_FONT_SIZE,
            reduce_motion: ReduceMotion::System,
            sidebar_tab: Filter::All,
        }
    }
}

impl Global for Settings {}

impl Settings {
    /// The saved settings, or the defaults if there are none (or they
    /// can't be read: a bad file shouldn't stop the app).
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        let settings = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                log::warn!(
                    "couldn't read {}: {error}; using the defaults",
                    path.display()
                );
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        settings.checked()
    }

    /// Within what's on offer, whatever the file said.
    fn checked(mut self) -> Self {
        self.font_size = self.font_size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        self
    }

    fn save(&self) {
        let Some(path) = path() else { return };
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
                std::fs::write(&path, json)
            });
        if let Err(error) = written {
            log::warn!("couldn't save the settings to {}: {error}", path.display());
        }
    }

    /// The app's settings (the defaults until `main` sets them).
    pub fn get(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULTS)
    }

    /// Remembers something about how the app was left (nothing to redraw
    /// for it, unlike [`Self::update`]), saving it if it changed.
    pub fn remember(cx: &mut App, change: impl FnOnce(&mut Self)) {
        let mut settings = Self::get(cx).clone();
        change(&mut settings);
        if &settings != Self::get(cx) {
            settings.save();
            cx.set_global(settings);
        }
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
        cx.set_global(settings);
        apply(window, cx);
    }
}

static DEFAULTS: Settings = Settings {
    appearance: Appearance::System,
    font_size: DEFAULT_FONT_SIZE,
    reduce_motion: ReduceMotion::System,
    sidebar_tab: Filter::All,
};

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("rochat").join("settings.json"))
}

/// Puts the settings into the theme: the mode, then the text size over
/// it. Switching mode reloads the theme file, size included, so this runs
/// after every switch, the OS's too.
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
    fn missing_and_odd_values_fall_back() {
        let settings: Settings = serde_json::from_str(r#"{"font_size": 99}"#).unwrap();
        let settings = settings.checked();
        assert_eq!(settings.appearance, Appearance::System);
        assert_eq!(settings.font_size, *FONT_SIZES.end());
        let settings: Settings = serde_json::from_str(r#"{"appearance": "dark"}"#).unwrap();
        assert_eq!(settings.appearance, Appearance::Dark);
        assert_eq!(settings.font_size, DEFAULT_FONT_SIZE);
        assert_eq!(settings.reduce_motion, ReduceMotion::System);
        let settings: Settings = serde_json::from_str(r#"{"reduce_motion": "off"}"#).unwrap();
        assert_eq!(settings.reduce_motion, ReduceMotion::Off);
    }
}
