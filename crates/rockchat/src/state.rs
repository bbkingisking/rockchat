//! How the app was left, to come back to it: the sidebar's tab. Not a
//! setting, so not in `settings.yaml` (which is for choices, and made to be
//! copied between machines): `state.yaml`, next to it.

use std::path::PathBuf;

use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};

use crate::room_list::Filter;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The sidebar's tab, to open on it again.
    pub sidebar_tab: Filter,
    /// The version an update installed, to say so once it runs (see
    /// `updates::announce`).
    pub updated_to: Option<String>,
    /// That release's page.
    pub update_notes: Option<String>,
    /// When a look for updates last got an answer from GitHub.
    pub updates_checked: Option<jiff::Timestamp>,
}

impl Global for State {}

static DEFAULT: State = State {
    sidebar_tab: Filter::All,
    updated_to: None,
    update_notes: None,
    updates_checked: None,
};

impl State {
    /// What was saved, or the defaults: nothing here is worth a complaint.
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_saphyr::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn get(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULT)
    }

    /// Changes it, saving it if anything changed.
    pub fn update(cx: &mut App, change: impl FnOnce(&mut Self)) {
        let mut state = Self::get(cx).clone();
        change(&mut state);
        if &state != Self::get(cx) {
            state.save();
            cx.set_global(state);
        }
    }

    fn save(&self) {
        let Some(path) = path() else { return };
        let written = serde_saphyr::to_string(self)
            .map_err(std::io::Error::other)
            .and_then(|yaml| {
                path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
                std::fs::write(&path, yaml)
            });
        if let Err(error) = written {
            log::warn!(
                "couldn't save the app's state to {}: {error}",
                path.display()
            );
        }
    }
}

fn path() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("state.yaml"))
}
