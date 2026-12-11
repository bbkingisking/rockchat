//! What GitHub says about the latest release, and what to make of it: is it
//! newer than this build, and which of its files is for this computer.
//! No networking here (that's `install.rs` and `mod.rs`), so it's testable.

use semver::Version;
use serde::Deserialize;

/// The latest release, as GitHub's `GET /repos/{repo}/releases/latest`
/// gives it (only the parts used). Drafts and pre-releases never show up
/// there.
#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    /// Like `v0.2.0`: the git tag the release workflow ran for.
    pub tag_name: String,
    /// The release's page, for its notes.
    pub html_url: String,
    pub assets: Vec<Asset>,
}

/// A file attached to a release.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    /// In bytes.
    pub size: u64,
}

/// A release worth installing: newer than what's running, with a file for
/// this computer.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub version: Version,
    pub asset: Asset,
    /// The release's page.
    pub notes_url: String,
}

/// The version in a tag: `v0.2.0` or `0.2.0`.
pub fn parse_tag(tag: &str) -> Option<Version> {
    Version::parse(tag.trim().trim_start_matches('v')).ok()
}

/// The release's file for `os` and `arch` (as in `std::env::consts`), as
/// `.github/workflows/release.yml` names them:
/// - macOS: `rockchat-<version>.dmg` (Apple silicon only);
/// - Linux: `rockchat-<version>-linux-<arch>.tar.gz`, the plain binary.
///
/// The RPMs are never picked: an RPM install doesn't update itself.
pub fn asset_for<'a>(assets: &'a [Asset], os: &str, arch: &str) -> Option<&'a Asset> {
    let wanted = |name: &str| match os {
        "macos" => arch == "aarch64" && name.starts_with("rockchat-") && name.ends_with(".dmg"),
        "linux" => {
            name.starts_with("rockchat-") && name.ends_with(&format!("-linux-{arch}.tar.gz"))
        }
        _ => false,
    };
    assets.iter().find(|asset| wanted(&asset.name))
}

/// What to install, if anything: the release, if it's newer than `current`
/// and has a file for `os`/`arch`.
///
/// `current` is the running version, or the one already installed and
/// waiting for a restart. Pre-release and build parts are ignored on both
/// sides: our tags are plain `vX.Y.Z`.
pub fn newer(release: &Release, current: &Version, os: &str, arch: &str) -> Option<Update> {
    let Some(version) = parse_tag(&release.tag_name) else {
        log::warn!(
            "updates: the latest release's tag {:?} isn't a version",
            release.tag_name
        );
        return None;
    };
    if plain(&version) <= plain(current) {
        log::debug!("updates: latest is {version}, not newer than {current}");
        return None;
    }
    let Some(asset) = asset_for(&release.assets, os, arch) else {
        log::warn!("updates: {version} has no file for {os}/{arch}");
        return None;
    };
    Some(Update {
        version,
        asset: asset.clone(),
        notes_url: release.html_url.clone(),
    })
}

fn plain(version: &Version) -> Version {
    Version::new(version.major, version.minor, version.patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            browser_download_url: format!("https://example.com/{name}"),
            size: 1,
        }
    }

    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            html_url: "https://example.com/release".into(),
            assets: vec![
                // First, so picking it by mistake would show.
                asset("rockchat-0.2.0-icons.tar.gz"),
                asset("rockchat-0.2.0.dmg"),
                asset("rockchat-0.2.0-1.fc42.x86_64.rpm"),
                asset("rockchat-0.2.0-linux-x86_64.tar.gz"),
                asset("rockchat-0.2.0-1.fc42.aarch64.rpm"),
                asset("rockchat-0.2.0-linux-aarch64.tar.gz"),
            ],
        }
    }

    #[test]
    fn tags_with_or_without_v() {
        assert_eq!(parse_tag("v0.2.0"), Some(Version::new(0, 2, 0)));
        assert_eq!(parse_tag("0.2.0"), Some(Version::new(0, 2, 0)));
        assert_eq!(parse_tag("latest"), None);
    }

    #[test]
    fn picks_this_computers_file_never_an_rpm_or_the_icons() {
        let assets = release("v0.2.0").assets;
        let name = |os, arch| asset_for(&assets, os, arch).map(|a| a.name.as_str());
        assert_eq!(name("macos", "aarch64"), Some("rockchat-0.2.0.dmg"));
        assert_eq!(name("macos", "x86_64"), None);
        assert_eq!(
            name("linux", "x86_64"),
            Some("rockchat-0.2.0-linux-x86_64.tar.gz")
        );
        assert_eq!(
            name("linux", "aarch64"),
            Some("rockchat-0.2.0-linux-aarch64.tar.gz")
        );
        assert_eq!(name("windows", "x86_64"), None);
    }

    #[test]
    fn only_newer_versions() {
        let current = Version::new(0, 1, 0);
        let update = newer(&release("v0.2.0"), &current, "linux", "x86_64").unwrap();
        assert_eq!(update.version, Version::new(0, 2, 0));
        assert!(newer(&release("v0.1.0"), &current, "linux", "x86_64").is_none());
        assert!(newer(&release("v0.0.9"), &current, "linux", "x86_64").is_none());
        // A pre-release part on the running build doesn't make 0.1.0 look newer.
        let dev = Version::parse("0.1.0-dev").unwrap();
        assert!(newer(&release("v0.1.0"), &dev, "linux", "x86_64").is_none());
    }

    #[test]
    fn newer_but_no_file_for_us_is_nothing() {
        let current = Version::new(0, 1, 0);
        assert!(newer(&release("v0.2.0"), &current, "macos", "x86_64").is_none());
    }

    #[test]
    fn reads_githubs_answer() {
        let json = r#"{
            "tag_name": "v0.2.0", "html_url": "https://github.com/o/r/releases/tag/v0.2.0",
            "draft": false, "prerelease": false,
            "assets": [{"name": "rockchat-0.2.0.dmg", "size": 12,
                        "browser_download_url": "https://github.com/o/r/releases/download/v0.2.0/rockchat-0.2.0.dmg",
                        "content_type": "application/x-apple-diskimage"}]
        }"#;
        let release: Release = serde_json::from_str(json).unwrap();
        assert_eq!(release.assets[0].size, 12);
    }
}
