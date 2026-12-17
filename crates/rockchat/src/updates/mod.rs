//! rockchat updating itself from its GitHub releases, after Zed's
//! `auto_update` crate.
//!
//! Quietly: the first look is an hour after launch, then hourly. A newer
//! release is downloaded and put in place in the background (see
//! `install.rs`), and the only sign is a "Restart to update" row in the
//! sidebar; none at all with the `updates` setting on quiet, and no hourly
//! look with it off. Failures of these hourly looks are only logged. Check for
//! Updates (in the app's menu on macOS, in yours in the sidebar on Linux)
//! looks at once, and says how it goes in a notification in the main window.
//!
//! Off where rockchat doesn't update itself, saying why when asked: local
//! builds (no repository baked in), sandbox runs, and package-manager
//! installs (the RPM), which aren't even told about new versions.
//!
//! After a restart into the new version, a notice says so, once.

mod install;
mod release;

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::*;
use semver::Version;

use crate::settings::{self, Settings};
use crate::state::State;
use crate::tokio_bridge;
use install::Target;
pub use install::Unavailable;

actions!(
    updates,
    [
        /// Looks for a newer rockchat now, saying what's found.
        CheckForUpdates,
    ]
);

/// How often to look for a newer release. The first look waits this long
/// too: opening the app to check something quickly shouldn't bring news of
/// updates.
const INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The GitHub repository (`owner/name`) releases come from. The release
/// workflow bakes it in; `ROCKCHAT_RELEASES_REPO` at run time overrides it
/// (to try updating against another repository). Local builds have none, so
/// they don't update.
fn repo() -> Option<String> {
    std::env::var("ROCKCHAT_RELEASES_REPO")
        .ok()
        .or_else(|| option_env!("ROCKCHAT_RELEASES_REPO").map(str::to_owned))
        .filter(|repo| !repo.trim().is_empty())
}

/// What the updater is doing, for its notification and the sidebar.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Idle,
    Checking,
    /// A look asked for found nothing newer.
    UpToDate,
    /// `progress` is 0 to 1.
    Downloading {
        version: Version,
        progress: f32,
    },
    Installing {
        version: Version,
    },
    /// Installed: runs from the next start.
    Ready {
        version: Version,
    },
    /// A look asked for failed.
    Failed(SharedString),
}

pub struct Updater {
    /// Where rockchat is installed, or why it doesn't update itself.
    target: Result<Target, Unavailable>,
    repo: String,
    status: Status,
    /// Whether someone asked and hasn't had an answer yet: how it goes is
    /// said until there's one.
    asked: bool,
    /// The notification saying what's under way is up.
    saying: bool,
    /// The look (and download, and install) under way.
    work: Option<Task<()>>,
    /// The hourly look; none while the `updates` setting is off.
    hourly: Option<Task<()>>,
    /// Starts or stops the hourly look as the setting changes.
    _setting: Subscription,
}

struct Global_(Entity<Updater>);

impl Global for Global_ {}

/// The running version.
pub fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate's version is semver")
}

/// Sets up the updater and its hourly look. Call once at launch.
pub fn init(cx: &mut App) {
    let target = match repo() {
        _ if crate::paths::sandboxed() => Err(Unavailable::Sandbox),
        None => Err(Unavailable::LocalBuild),
        Some(_) => install::locate(cx.app_path().ok()),
    };
    match &target {
        Ok(target) => log::debug!("updates: on, for {target:?}"),
        Err(why) => log::debug!("updates: off: {why:?}"),
    }
    let updater = cx.new(|cx| {
        let mut updater = Updater {
            target,
            repo: repo().unwrap_or_default(),
            status: Status::Idle,
            asked: false,
            saying: false,
            work: None,
            hourly: None,
            // Settings are set again whenever they change (from the
            // window, or settings.yaml edited by hand).
            _setting: cx.observe(&settings::store(cx), |this: &mut Updater, _, cx| {
                this.follow_setting(cx)
            }),
        };
        updater.follow_setting(cx);
        updater
    });
    cx.observe(&updater, say).detach();
    cx.set_global(Global_(updater));
    cx.on_action(|_: &CheckForUpdates, cx| ask(cx));
}

/// Looks for a newer rockchat because someone asked, and says how it goes
/// in the main window, brought to the front.
pub fn ask(cx: &mut App) {
    // Once the click or key that asked is done with: until then GPUI is
    // busy with its window.
    cx.defer(|cx| {
        if let Some(main) = crate::menus::main_window(cx) {
            _ = cx.update_window(main, |_, window, _| window.activate_window());
        }
        if let Some(updater) = Updater::get(cx) {
            updater.update(cx, |updater, cx| updater.check(true, cx));
        }
    });
}

/// The kind of the updater's notification: there's one at a time, each
/// taking the place of the one before.
struct Said;

/// Says how a look that was asked for is going, or its answer.
fn say(updater: Entity<Updater>, cx: &mut App) {
    let this = updater.read(cx);
    if !this.asked {
        return;
    }
    let Some(main) = crate::menus::main_window(cx) else {
        return;
    };
    let (working, saying) = (this.working().is_some(), this.saying);
    let notification = if working {
        // Its text follows the progress by itself.
        Notification::new()
            .with_type(NotificationType::Info)
            .autohide(false)
            .content(|_, _, cx| {
                let text = Updater::get(cx).and_then(|updater| updater.read(cx).working());
                div()
                    .text_sm()
                    .child(text.unwrap_or_default())
                    .into_any_element()
            })
    } else {
        let Some(answer) = this.answer() else { return };
        log::debug!("updates: the answer: {}", answer.text);
        let notification = Notification::new()
            .with_type(answer.kind)
            .message(answer.text);
        match answer.restart {
            true => notification.autohide(false).action(|_, _, _| {
                Button::new("restart-to-update")
                    .primary()
                    .label("Restart")
                    .on_click(|_, _, cx| restart(cx))
            }),
            false => notification,
        }
    };
    updater.update(cx, |this, _| {
        this.asked = working;
        this.saying = working;
    });
    let said = cx.update_window(main, |_, window, cx| {
        if working && saying {
            window.refresh();
        } else {
            window.push_notification(notification.id::<Said>(), cx);
        }
    });
    if let Err(error) = said {
        log::debug!("updates: no main window to say it in: {error}");
    }
}

/// What came of a look that was asked for.
struct Answer {
    kind: NotificationType,
    text: String,
    /// With a button to restart into the new version.
    restart: bool,
}

impl Updater {
    /// Starts the hourly look if the setting wants it and it isn't running,
    /// or stops it. Started, the first look is an hour away.
    fn follow_setting(&mut self, cx: &mut Context<Self>) {
        let wanted = self.target.is_ok() && Settings::get(cx).updates != settings::Updates::Off;
        if wanted == self.hourly.is_some() {
            return;
        }
        if !wanted {
            log::debug!("updates: hourly look off");
            self.hourly = None;
            return;
        }
        log::debug!("updates: hourly look on, the first in {INTERVAL:?}");
        self.hourly = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(INTERVAL).await;
                if this.update(cx, |this, cx| this.check(false, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    pub fn get(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<Global_>().map(|global| global.0.clone())
    }

    /// What's under way, in words; `None` if nothing is.
    fn working(&self) -> Option<String> {
        match &self.status {
            Status::Checking => Some("Looking for updates…".into()),
            Status::Downloading { version, progress } => Some(format!(
                "Downloading rockchat {version}… {:.0}%",
                progress * 100.
            )),
            Status::Installing { version } => Some(format!("Installing rockchat {version}…")),
            Status::Idle | Status::UpToDate | Status::Ready { .. } | Status::Failed(_) => None,
        }
    }

    /// The answer for whoever asked, once there is one.
    fn answer(&self) -> Option<Answer> {
        let (kind, text, restart) = match (&self.target, &self.status) {
            (Err(why), _) => (NotificationType::Info, why.explain(), false),
            (_, Status::UpToDate) => (
                NotificationType::Success,
                format!("rockchat {} is up to date.", current()),
                false,
            ),
            (_, Status::Ready { version }) => (
                NotificationType::Success,
                format!("rockchat {version} is ready."),
                true,
            ),
            (_, Status::Failed(error)) => (
                NotificationType::Error,
                format!("Couldn't update: {error}"),
                false,
            ),
            _ => return None,
        };
        Some(Answer {
            kind,
            text,
            restart,
        })
    }

    /// The version waiting for a restart, if the sidebar is to show it: not
    /// with the `updates` setting on quiet (or off: then it was asked for,
    /// and the answer said so).
    pub fn ready_to_show(&self, cx: &App) -> Option<&Version> {
        (Settings::get(cx).updates == settings::Updates::Notify)
            .then(|| self.ready())
            .flatten()
    }

    /// The version waiting for a restart, if there is one.
    pub fn ready(&self) -> Option<&Version> {
        match &self.status {
            Status::Ready { version } => Some(version),
            _ => None,
        }
    }

    /// Looks for a newer release, and if there is one downloads and
    /// installs it. `asked`: by someone, not the hourly look.
    pub fn check(&mut self, asked: bool, cx: &mut Context<Self>) {
        let Ok(target) = self.target.clone() else {
            log::debug!("updates: not looking, this copy doesn't update itself");
            self.asked |= asked;
            return cx.notify();
        };
        if self.work.is_some() {
            log::debug!("updates: already looking");
            self.asked |= asked;
            return cx.notify();
        }
        log::debug!(
            "updates: looking ({})",
            if asked { "asked" } else { "hourly" }
        );
        self.asked = asked;
        // Anything newer is compared with what's installed: the version
        // waiting for a restart, if there is one.
        let ready = self.ready().cloned();
        if ready.is_none() {
            self.status = Status::Checking;
        }
        cx.notify();
        let repo = self.repo.clone();
        self.work = Some(cx.spawn(async move |this, cx| {
            let result = Self::update(this.clone(), target, repo, ready.clone(), cx).await;
            _ = this.update(cx, |this, cx| {
                this.work = None;
                match result {
                    Ok(Some(version)) => {
                        log::info!("updates: {version} installed; runs from the next start");
                        this.status = Status::Ready { version };
                    }
                    Ok(None) => {
                        this.status = match ready {
                            Some(version) => Status::Ready { version },
                            None if this.asked => Status::UpToDate,
                            None => Status::Idle,
                        };
                    }
                    Err(error) if this.asked => {
                        log::warn!("updates: {error}");
                        this.status = Status::Failed(error.into());
                    }
                    Err(error) => {
                        // An hourly look, e.g. while offline: not worth a word.
                        log::info!("updates: hourly look failed: {error}");
                        this.status = match ready {
                            Some(version) => Status::Ready { version },
                            None => Status::Idle,
                        };
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The look, download and install. The installed version, if there was
    /// something newer than `ready` (or the running version).
    async fn update(
        this: WeakEntity<Self>,
        target: Target,
        repo: String,
        ready: Option<Version>,
        cx: &mut AsyncApp,
    ) -> Result<Option<Version>, String> {
        let latest = tokio_bridge::run(async move { install::latest(&repo).await }).await?;
        let installed = ready.unwrap_or_else(current);
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        let Some(update) = release::newer(&latest, &installed, os, arch) else {
            return Ok(None);
        };
        log::info!("updates: {} is out, downloading it", update.version);

        let version = update.version.clone();
        let set = |status: Status, cx: &mut AsyncApp| {
            _ = this.update(cx, |this, cx| {
                this.status = status;
                cx.notify();
            });
        };
        set(
            Status::Downloading {
                version: version.clone(),
                progress: 0.,
            },
            cx,
        );

        // A folder for the download, removed whatever happens.
        let work = Work::new()?;
        let (progress, mut progress_seen) = tokio::sync::watch::channel(0f32);
        let shown = {
            let this = this.clone();
            let version = version.clone();
            cx.spawn(async move |cx| {
                while progress_seen.changed().await.is_ok() {
                    let progress = *progress_seen.borrow_and_update();
                    _ = this.update(cx, |this, cx| {
                        this.status = Status::Downloading {
                            version: version.clone(),
                            progress,
                        };
                        cx.notify();
                    });
                }
            })
        };
        let dir = work.0.clone();
        let asset = update.asset.clone();
        let downloaded =
            tokio_bridge::run(async move { install::download(asset, dir, progress).await }).await;
        drop(shown);
        let downloaded = downloaded?;

        set(
            Status::Installing {
                version: version.clone(),
            },
            cx,
        );
        let work_dir = work.0.clone();
        cx.background_spawn(async move { install::install(&target, &downloaded, &work_dir) })
            .await?;
        drop(work);

        // Said once, after the restart.
        let notes = update.notes_url.clone();
        let updated_to = version.to_string();
        cx.update(|cx| {
            State::update(cx, |state| {
                state.updated_to = Some(updated_to);
                state.update_notes = Some(notes);
            })
        });
        Ok(Some(version))
    }
}

/// Quits and starts the new version.
pub fn restart(cx: &mut App) {
    log::info!("updates: restarting into the new version");
    let target = Updater::get(cx).and_then(|updater| updater.read(cx).target.clone().ok());
    // On macOS, through `open`, not GPUI's restart: that leaves a script
    // behind waiting for this process to end, and macOS reports a process
    // outliving its app as "rockchat added items that can run in the
    // background". Opened by macOS, the new copy isn't ours; it waits for
    // this one to be gone itself (`wait_for_previous`).
    #[cfg(target_os = "macos")]
    if let Some(Target::Bundle(app)) = &target {
        let opened = std::process::Command::new("/usr/bin/open")
            .arg("-n")
            .arg(app)
            .arg("--args")
            .arg(AFTER)
            .arg(std::process::id().to_string())
            .status();
        match opened {
            Ok(status) if status.success() => {
                log::debug!("updates: opened {}; quitting", app.display());
                cx.quit();
                return;
            }
            Ok(status) => log::warn!("updates: open {} said {status}", app.display()),
            Err(error) => log::warn!("updates: couldn't run open: {error}"),
        }
    }
    let path = target.and_then(|target| target.restart_path());
    if let Some(path) = path {
        cx.set_restart_path(path);
    }
    cx.restart();
}

/// Given to the new copy by `restart`, with this process's ID after it.
const AFTER: &str = "--after-update-of";

/// Started by `restart` (on macOS): waits, a few seconds at most, for the
/// copy being replaced to have quit, so the two don't run at once.
pub fn wait_for_previous() {
    let mut args = std::env::args();
    let Some(pid) = args
        .position(|arg| arg == AFTER)
        .and_then(|_| args.next())
        .and_then(|pid| pid.parse::<i32>().ok())
    else {
        return;
    };
    #[cfg(unix)]
    {
        log::debug!("updates: waiting for {pid}, the version replaced, to quit");
        let started = std::time::Instant::now();
        // `kill` with no signal only asks whether it's still there.
        // SAFETY: sends nothing; `pid` is just a number.
        while unsafe { libc::kill(pid, 0) } == 0 {
            if started.elapsed() > Duration::from_secs(10) {
                log::warn!("updates: {pid} is still running; starting anyway");
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// A folder in the temp folder for an update's download, removed when
/// dropped.
struct Work(PathBuf);

impl Work {
    fn new() -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("rockchat-update-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)
            .map_err(|error| format!("couldn't create {}: {error}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            log::warn!("updates: couldn't remove {}: {error}", self.0.display());
        }
    }
}

/// After an update, says so once, in the main window: "Updated to 0.2.0",
/// opening the release's page when clicked.
pub fn announce(window: &mut Window, cx: &mut App) {
    let state = State::get(cx);
    let Some(version) = state.updated_to.clone() else {
        return;
    };
    let notes = state.update_notes.clone();
    State::update(cx, |state| {
        state.updated_to = None;
        state.update_notes = None;
    });
    // Not this version: the update didn't take (or something else
    // replaced the app since). Nothing to say.
    if Version::parse(&version).ok() != Some(current()) {
        log::debug!("updates: {version} was installed, but {} runs", current());
        return;
    }
    log::debug!("updates: announcing the update to {version}");
    let mut notification = Notification::new()
        .with_type(NotificationType::Success)
        .title(format!("Updated to rockchat {version}"));
    if let Some(notes) = notes {
        notification = notification
            .message("Click for what's new.")
            .on_click(move |_, _, cx| cx.open_url(&notes));
    }
    window.push_notification(notification, cx);
}
