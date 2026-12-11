//! The icons rockchat draws itself, bundled into the app.
//!
//! GPUI Kit's own `Assets` holds only the ~100 icons its components use; an
//! icon outside that set is silently drawn as nothing. So every `IconName`
//! this app uses must be listed here too. (`AllAssets` would bundle all
//! ~1,600 Lucide icons instead, at a few megabytes.)

use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    OurIcons,
    [
        // Room kinds, in the room list and its tabs; all of them, in the tabs.
        Asterisk,
        Hash,
        AtSign,
        Headset,
        MessageCircle,
        // Markers under messages.
        Paperclip,
        // Replying: in a message's menu, behind a swiped one, above the composer.
        Reply,
        // Forwarding: in a message's menu, above the composer.
        Forward,
        // A message's menu: copying, editing (and above the composer), deleting.
        Copy,
        Pencil,
        Trash,
        // The composer: sending, and its emoji picker.
        SendHorizontal,
        FaceSlightlySmiling,
        // The settings window: the text size, and putting a default back.
        Minus,
        Plus,
        RotateCcw,
        // Attachments' cards, and files waiting to be sent.
        Image,
        Film,
        Music,
        File,
        FileText,
        FileArchive,
        FileSpreadsheet,
        // Saving an attachment: in a message's menu, in the picture viewer.
        Download,
    ]
);

/// Our icons, then GPUI Kit's. Give this to the application.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match OurIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(OurIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::assets::IconName;

    /// Every `IconName::…` written in the app's code, found by reading it.
    fn icons_used() -> Vec<String> {
        let sources = [
            include_str!("main.rs"),
            include_str!("login.rs"),
            include_str!("workspace.rs"),
            include_str!("room_view.rs"),
            include_str!("attachments.rs"),
            include_str!("uploads.rs"),
        ];
        let mut names: Vec<String> = sources
            .iter()
            .flat_map(|source| source.split("IconName::").skip(1))
            .map(|rest| {
                rest.chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect()
            })
            .collect();
        names.sort();
        names.dedup();
        names
    }

    #[test]
    fn every_icon_used_is_bundled() {
        let used = icons_used();
        assert!(
            used.contains(&"SendHorizontal".to_owned()),
            "the scan works"
        );
        for name in used {
            let icon = IconName::ALL
                .iter()
                .find(|icon| format!("{icon:?}") == name)
                .unwrap_or_else(|| panic!("no icon called {name}"));
            // GPUI Kit answers a missing icon with an error, ours with `None`.
            let bytes = AppAssets.load(&icon.path()).ok().flatten();
            assert!(
                bytes.is_some(),
                "{name} isn't bundled: add it to `OurIcons`"
            );
        }
    }
}
