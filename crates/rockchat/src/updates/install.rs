//! The work of updating: where rockchat is installed and whether it may
//! update itself there, asking GitHub for the latest release, downloading
//! it, and putting it in place.
//!
//! Putting it in place is atomic, so there's never a half-old, half-new
//! app, nor a moment with none:
//! - macOS: the new `rockchat.app` is copied into a folder next to the
//!   installed one (same disk), then the two swap places in one step
//!   (`renamex_np` with `RENAME_SWAP`, as Sparkle does). Where swapping
//!   isn't supported, two renames, putting the old one back if the second
//!   fails.
//! - Linux: the new binary is copied next to the installed one, then
//!   renamed over it, which replaces a file in one step.
//!
//! The running app is unaffected either way: it keeps the files it has
//! open, and the new version runs from the next start.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use tokio::sync::watch;

use super::release::{Asset, Release};

/// Where rockchat is installed, as something it can update.
#[derive(Debug, Clone)]
pub enum Target {
    /// macOS: the `.app` bundle.
    Bundle(PathBuf),
    /// Linux: the binary (from the release's `.tar.gz`).
    Binary(PathBuf),
}

impl Target {
    /// What to run on restart, if not the usual: on Linux the binary's
    /// path, as the running process's own now names the replaced file.
    pub fn restart_path(&self) -> Option<PathBuf> {
        match self {
            Target::Bundle(_) => None,
            Target::Binary(path) => Some(path.clone()),
        }
    }
}

/// Why this copy of rockchat doesn't update itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Unavailable {
    /// Built locally, not by the release workflow: there's no repository to
    /// look in.
    LocalBuild,
    /// A sandbox run (`examples/sandbox.rs`).
    Sandbox,
    /// Installed with a package manager (the RPM): updating is its job. The
    /// marker file's text, if it has any.
    PackageManager(Option<String>),
    /// Not run from an installed app: e.g. `cargo run` on macOS.
    NotInstalled,
    /// macOS runs it from a hidden copy (App Translocation), or from the
    /// disk image: it has to be moved to Applications first.
    NotMoved,
    /// rockchat can't write to the folder it's in.
    ReadOnly(PathBuf),
    /// No releases for this OS.
    Platform,
}

impl Unavailable {
    /// What to say when updates are asked for.
    pub fn explain(&self) -> String {
        match self {
            Unavailable::LocalBuild => {
                "This build was made locally, so it doesn't update itself.".into()
            }
            Unavailable::Sandbox => "Sandbox runs don't update themselves.".into(),
            Unavailable::PackageManager(Some(text)) => text.clone(),
            Unavailable::PackageManager(None) => {
                "Updates are managed by your package manager.".into()
            }
            Unavailable::NotInstalled => {
                "Not running from an installed app, so it doesn't update itself.".into()
            }
            Unavailable::NotMoved => {
                "Move rockchat to your Applications folder to get updates.".into()
            }
            Unavailable::ReadOnly(dir) => format!(
                "rockchat can't write to {}, so it can't update itself there.",
                dir.display()
            ),
            Unavailable::Platform => "There are no releases for this system.".into(),
        }
    }
}

/// The file an RPM installs next to the binary (`<prefix>/lib/rockchat/`)
/// to say a package manager looks after it. Its text, if any, is the
/// answer to Check for Updates. See `linux/rockchat.spec`.
const PACKAGE_MANAGER_MARKER: &str = "lib/rockchat/package-manager";

/// Where the running app is installed, if it can update itself there.
/// `app_path` is GPUI's `cx.app_path()`: the bundle on macOS.
pub fn locate(app_path: Option<PathBuf>) -> Result<Target, Unavailable> {
    if cfg!(target_os = "macos") {
        let Some(app) = app_path.filter(|path| path.extension().is_some_and(|ext| ext == "app"))
        else {
            return Err(Unavailable::NotInstalled);
        };
        let shown = app.to_string_lossy();
        if shown.contains("/AppTranslocation/") || shown.starts_with("/Volumes/") {
            return Err(Unavailable::NotMoved);
        }
        let parent = app.parent().ok_or(Unavailable::NotInstalled)?;
        if !writable(parent) {
            return Err(Unavailable::ReadOnly(parent.to_owned()));
        }
        Ok(Target::Bundle(app))
    } else if cfg!(target_os = "linux") {
        let exe = std::env::current_exe()
            .and_then(|exe| exe.canonicalize())
            .map_err(|_| Unavailable::NotInstalled)?;
        let dir = exe.parent().ok_or(Unavailable::NotInstalled)?;
        if let Some(prefix) = dir.parent() {
            let marker = prefix.join(PACKAGE_MANAGER_MARKER);
            if marker.exists() {
                let text = std::fs::read_to_string(&marker)
                    .ok()
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty());
                return Err(Unavailable::PackageManager(text));
            }
        }
        if !writable(dir) {
            return Err(Unavailable::ReadOnly(dir.to_owned()));
        }
        Ok(Target::Binary(exe))
    } else {
        Err(Unavailable::Platform)
    }
}

/// Whether this process may create files in `dir`.
fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(dir) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a valid C string; access() only reads it.
    unsafe { libc::access(dir.as_ptr(), libc::W_OK) == 0 }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        // GitHub's API turns away requests without one.
        .user_agent(concat!("rockchat/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        // A connection that died (e.g. while the computer slept) fails
        // instead of hanging forever.
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|error| format!("couldn't start the HTTP client: {error}"))
}

/// The latest release in `repo` (`owner/name`). On tokio.
pub async fn latest(repo: &str) -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    log::debug!("updates: asking {url}");
    let response = client()?
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|error| format!("couldn't reach GitHub: {error}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("no releases found".into());
    }
    if !status.is_success() {
        return Err(format!("GitHub answered {status}"));
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("couldn't read GitHub's answer: {error}"))?;
    serde_json::from_slice(&body).map_err(|error| format!("couldn't read GitHub's answer: {error}"))
}

/// Downloads `asset` into `dir`, telling `progress` how far along it is
/// (0 to 1) as it goes. Returns the file's path. On tokio.
pub async fn download(
    asset: Asset,
    dir: PathBuf,
    progress: watch::Sender<f32>,
) -> Result<PathBuf, String> {
    log::debug!(
        "updates: downloading {} ({} bytes) into {}",
        asset.name,
        asset.size,
        dir.display()
    );
    let path = dir.join(&asset.name);
    let mut response = client()?
        .get(&asset.browser_download_url)
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|error| format!("couldn't download {}: {error}", asset.name))?;
    let mut file = std::fs::File::create(&path)
        .map_err(|error| format!("couldn't create {}: {error}", path.display()))?;
    let mut done: u64 = 0;
    let mut percent = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("the download of {} broke off: {error}", asset.name))?
    {
        file.write_all(&chunk)
            .map_err(|error| format!("couldn't write {}: {error}", path.display()))?;
        done += chunk.len() as u64;
        // Only when the whole percent changes, so the UI isn't redrawn for
        // every chunk. (No size, no percent.)
        if let Some(now) = (done * 100).checked_div(asset.size) {
            let now = now.min(100);
            if now != percent {
                percent = now;
                _ = progress.send(now as f32 / 100.);
            }
        }
    }
    file.flush()
        .map_err(|error| format!("couldn't write {}: {error}", path.display()))?;
    if asset.size > 0 && done != asset.size {
        return Err(format!(
            "the download of {} was {done} bytes, not {}",
            asset.name, asset.size
        ));
    }
    log::debug!("updates: downloaded {}", path.display());
    Ok(path)
}

/// Puts the downloaded release in place of the installed app. Blocking:
/// run it off the main thread. `work` is a folder for the work, removed
/// by the caller afterwards.
pub fn install(target: &Target, downloaded: &Path, work: &Path) -> Result<(), String> {
    match target {
        Target::Bundle(app) => install_bundle(downloaded, app, work),
        Target::Binary(exe) => install_binary(downloaded, exe, work),
    }
}

/// A folder next to `installed` (so on the same disk) for the new version
/// until it swaps in. Hidden, and named after this process so that leftovers
/// of an earlier, interrupted update can be told apart and cleared.
struct Staging(PathBuf);

impl Staging {
    const PREFIX: &str = ".rockchat-update-";

    fn new(installed: &Path) -> Result<Self, String> {
        let parent = installed
            .parent()
            .ok_or_else(|| format!("{} has no folder", installed.display()))?;
        // Leftovers of an update that was cut short (a crash, a power cut).
        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(Self::PREFIX)
                {
                    log::debug!("updates: clearing leftover {}", entry.path().display());
                    remove(&entry.path());
                }
            }
        }
        let path = parent.join(format!("{}{}", Self::PREFIX, std::process::id()));
        std::fs::create_dir(&path)
            .map_err(|error| format!("couldn't write to {}: {error}", parent.display()))?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    /// Gone, whatever happened: after a swap it holds the old version.
    fn drop(&mut self) {
        remove(&self.0);
    }
}

fn remove(path: &Path) {
    let removed = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if let Err(error) = removed {
        log::warn!("updates: couldn't remove {}: {error}", path.display());
    }
}

/// Runs a command, turning a failure into a message with its output.
fn run(command: &mut Command) -> Result<(), String> {
    log::debug!("updates: running {command:?}");
    let output = command
        .output()
        .map_err(|error| format!("couldn't run {command:?}: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{command:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Takes the quarantine mark off `path` (and all in it, if `all`), if it has
/// one. Not worth failing an update over: at worst, macOS asks once.
fn unquarantine(path: &Path, all: bool) {
    let mut xattr = Command::new("xattr");
    xattr.arg(if all { "-dr" } else { "-d" });
    // Says so (and fails) if there was none: that's fine too.
    match xattr.arg("com.apple.quarantine").arg(path).output() {
        Ok(_) => log::debug!("updates: no quarantine mark on {}", path.display()),
        Err(error) => log::warn!("updates: couldn't run xattr: {error}"),
    }
}

/// Whether `new` is intact and signed as `installed` is: it meets the
/// installed app's own designated requirement (its identifier and
/// certificate), as `codesign` checks it.
fn same_signature(installed: &Path, new: &Path) -> Result<(), String> {
    let shown = Command::new("codesign")
        .args(["-d", "-r-"])
        .arg(installed)
        .output()
        .map_err(|error| format!("couldn't run codesign: {error}"))?;
    // `designated => <requirement>`, on standard out or error by version.
    let text = [shown.stdout, shown.stderr]
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .join("\n");
    let requirement = text
        .lines()
        .find_map(|line| line.strip_prefix("designated => "))
        .ok_or("this copy of rockchat has no signature to check the update against")?;
    log::debug!("updates: the update must meet {requirement}");
    run(Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R={requirement}"))
        .arg(new))
    .map_err(|error| {
        format!(
            "the update isn't signed like this copy of rockchat, so it wasn't installed ({error})"
        )
    })
}

/// macOS: mounts the `.dmg`, copies its app next to the installed one,
/// swaps them.
fn install_bundle(dmg: &Path, app: &Path, work: &Path) -> Result<(), String> {
    // macOS marks what rockchat downloads as from the internet (quarantine),
    // and the mark passes from the disk image to the app copied off it. A
    // marked app is checked by Gatekeeper ("can't be verified…") and run
    // from a random read-only copy (App Translocation), which also makes it
    // look as if it weren't in Applications. We fetched and checked it
    // ourselves, so the mark is taken off, as Sparkle does.
    unquarantine(dmg, false);
    let mount = work.join("mount");
    run(Command::new("hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-readonly",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&mount)
        .arg(dmg))?;
    let mounted = Mounted(mount.clone());

    // The app on the disk image: the one `.app` in it.
    let new_app = std::fs::read_dir(&mount)
        .map_err(|error| format!("couldn't read the disk image: {error}"))?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "app"))
        .ok_or("the disk image has no app on it")?;

    let staging = Staging::new(app)?;
    let staged = staging
        .0
        .join(app.file_name().ok_or("the app has no name")?);
    // `ditto`, not `cp -R`: it keeps everything a bundle needs, its code
    // signature included. And the quarantine mark, if any is left, even
    // with `--noqtn` (tried): hence taking it off after.
    run(Command::new("ditto").arg(&new_app).arg(&staged))?;
    drop(mounted);
    // Taking the mark off skips Gatekeeper's check, so this one instead:
    // the new app must be signed as this one is, by the same certificate.
    same_signature(app, &staged)?;
    unquarantine(&staged, true);

    replace(app, &staged, &staging.0.join("old.app"))?;
    log::debug!("updates: swapped the new app into {}", app.display());

    // Tells Launch Services the app changed (Sparkle does the same).
    if let Err(error) = touch(app) {
        log::warn!("updates: couldn't touch {}: {error}", app.display());
    }
    Ok(())
}

/// A mounted disk image, unmounted when dropped: even when the install
/// fails halfway, it isn't left mounted.
struct Mounted(PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Err(error) = run(Command::new("hdiutil")
            .arg("detach")
            .arg("-force")
            .arg(&self.0))
        {
            log::warn!("updates: {error}");
        }
    }
}

/// Puts `new` where `installed` is. Swaps them in one step where the disk
/// can; else moves `installed` to `aside` and `new` in its place, moving it
/// back if that fails.
fn replace(installed: &Path, new: &Path, aside: &Path) -> Result<(), String> {
    match swap(installed, new) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(format!("couldn't replace {}: {error}", installed.display()));
        }
        Err(error) => log::warn!("updates: couldn't swap ({error}); renaming instead"),
    }
    std::fs::rename(installed, aside)
        .map_err(|error| format!("couldn't move {} aside: {error}", installed.display()))?;
    if let Err(error) = std::fs::rename(new, installed) {
        // Put the old one back, or the staging folder's cleanup would
        // delete the only copy.
        if let Err(back) = std::fs::rename(aside, installed) {
            log::error!(
                "updates: couldn't put {} back from {}: {back}",
                installed.display(),
                aside.display()
            );
        }
        return Err(format!("couldn't move the new app in: {error}"));
    }
    Ok(())
}

/// Swaps two paths in one step.
#[cfg(target_os = "macos")]
fn swap(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let a = std::ffi::CString::new(a.as_os_str().as_bytes())?;
    let b = std::ffi::CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: valid C strings, only read.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn swap(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Sets a file's modified time to now.
fn touch(path: &Path) -> std::io::Result<()> {
    std::fs::File::open(path)?.set_modified(std::time::SystemTime::now())
}

/// Linux: unpacks the `.tar.gz`, copies its binary next to the installed
/// one and renames it over it.
fn install_binary(tar_gz: &Path, exe: &Path, work: &Path) -> Result<(), String> {
    let unpacked = work.join("unpacked");
    std::fs::create_dir_all(&unpacked)
        .map_err(|error| format!("couldn't create {}: {error}", unpacked.display()))?;
    run(Command::new("tar")
        .arg("-xzf")
        .arg(tar_gz)
        .arg("-C")
        .arg(&unpacked))?;
    let new_exe = unpacked.join("rockchat");
    if !new_exe.is_file() {
        return Err("the download has no rockchat in it".into());
    }

    let staging = Staging::new(exe)?;
    let staged = staging.0.join("rockchat");
    std::fs::copy(&new_exe, &staged)
        .map_err(|error| format!("couldn't copy the new rockchat: {error}"))?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("couldn't make the new rockchat runnable: {error}"))?;
    }
    // Replacing a file by renaming is one step on Linux.
    std::fs::rename(&staged, exe)
        .map_err(|error| format!("couldn't replace {}: {error}", exe.display()))?;
    log::debug!("updates: replaced {}", exe.display());
    Ok(())
}

#[cfg(test)]
mod tests {

    /// The mark macOS puts on downloads comes off a file, and off a
    /// bundle's insides too.
    #[cfg(target_os = "macos")]
    #[test]
    fn unquarantine_takes_the_mark_off() {
        use std::process::Command;
        let marked = |path: &std::path::Path| {
            Command::new("xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(path)
                .output()
                .unwrap()
                .status
                .success()
        };
        let mark = |path: &std::path::Path| {
            let status = Command::new("xattr")
                .args(["-w", "com.apple.quarantine", "0083;00000000;rockchat;"])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success());
        };
        let dir = std::env::temp_dir().join(format!("rockchat-qtn-test-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        let bundle = dir.join("x.app");
        let inner = bundle.join("Contents/MacOS/x");
        std::fs::create_dir_all(inner.parent().unwrap()).unwrap();
        std::fs::write(&inner, b"").unwrap();
        let dmg = dir.join("x.dmg");
        std::fs::write(&dmg, b"").unwrap();
        for path in [&bundle, &inner, &dmg] {
            mark(path);
            assert!(marked(path));
        }

        super::unquarantine(&dmg, false);
        super::unquarantine(&bundle, true);
        assert!(!marked(&dmg) && !marked(&bundle) && !marked(&inner));
        // None left: still fine.
        super::unquarantine(&dmg, false);
        _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rockchat-install-test-{name}-{}",
            std::process::id()
        ));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A pretend app: a folder with a version file in it.
    fn app(at: &Path, version: &str) {
        std::fs::create_dir_all(at.join("Contents")).unwrap();
        std::fs::write(at.join("Contents/version"), version).unwrap();
    }

    fn version(at: &Path) -> String {
        std::fs::read_to_string(at.join("Contents/version")).unwrap()
    }

    #[test]
    fn replace_puts_the_new_app_in_place() {
        let dir = temp("replace");
        let (installed, new) = (dir.join("rockchat.app"), dir.join("stage/rockchat.app"));
        app(&installed, "old");
        app(&new, "new");
        replace(&installed, &new, &dir.join("stage/old.app")).unwrap();
        assert_eq!(version(&installed), "new");
        _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_clears_leftovers_and_itself() {
        let dir = temp("staging");
        let installed = dir.join("rockchat.app");
        app(&installed, "old");
        let leftover = dir.join(".rockchat-update-1");
        std::fs::create_dir(&leftover).unwrap();
        let staging = Staging::new(&installed).unwrap();
        assert!(!leftover.exists());
        let path = staging.0.clone();
        assert!(path.exists());
        drop(staging);
        assert!(!path.exists());
        assert!(installed.exists());
        _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_explains_itself() {
        assert!(
            Unavailable::PackageManager(None)
                .explain()
                .contains("package manager")
        );
        assert_eq!(
            Unavailable::PackageManager(Some("Use dnf.".into())).explain(),
            "Use dnf."
        );
    }
}
