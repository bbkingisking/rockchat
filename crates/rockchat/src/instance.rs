//! One rockchat at a time, on Linux: starting it again (from a launcher,
//! say) while it runs, closed to the tray or not, shows the running one's
//! window instead of opening a second copy, which would share its login and
//! cache. macOS does this by itself.
//!
//! As Zed does (`crates/zed/src/zed/open_listener.rs`): the running copy
//! listens on a socket in the data folder. A new one first tries to say
//! "show" there; if it's heard, it quits. If nobody listens (the first copy,
//! or one that crashed and left the socket file), it takes the socket
//! itself. The sandbox has a data folder of its own, so it runs alongside.

use std::io::ErrorKind;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

use gpui_kit::{App, AsyncApp};

/// What a running copy is asked: show its window.
const SHOW: &[u8] = b"show";

/// Whether this copy should run.
pub enum Start {
    /// It's the only one: it listens here (see [`listen`]).
    Alone(UnixDatagram),
    /// Another copy runs and was asked to show itself: this one quits.
    Shown,
    /// The socket couldn't be set up: runs anyway, as before.
    Unchecked,
}

fn socket() -> Option<PathBuf> {
    Some(crate::paths::data_dir()?.join("rockchat.sock"))
}

/// Before anything else: asks a running copy to show itself, or takes over.
pub fn start() -> Start {
    let Some(path) = socket() else {
        log::warn!("instance: no data folder, so no check for another copy");
        return Start::Unchecked;
    };
    start_at(&path)
}

/// Asks the copy listening at `path` to show its window.
fn ask_to_show(path: &Path) -> std::io::Result<usize> {
    let socket = UnixDatagram::unbound()?;
    socket.connect(path)?;
    socket.send(SHOW)
}

fn start_at(path: &Path) -> Start {
    match ask_to_show(path) {
        Ok(_) => {
            log::info!("instance: rockchat is already running; showing it");
            return Start::Shown;
        }
        // Left by a copy that crashed: nobody listens.
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            log::debug!("instance: removing a socket nobody listens on");
            _ = std::fs::remove_file(path);
        }
        Err(error) => log::debug!("instance: no other copy ({error})"),
    }
    if let Some(folder) = path.parent()
        && let Err(error) = std::fs::create_dir_all(folder)
    {
        log::warn!("instance: couldn't make {}: {error}", folder.display());
        return Start::Unchecked;
    }
    listen_or_show(path)
}

/// Listens at `path`; if another copy started at the same moment got there
/// first (both found nobody), asks it to show instead of running as well.
fn listen_or_show(path: &Path) -> Start {
    match UnixDatagram::bind(path) {
        Ok(socket) => {
            log::debug!("instance: listening on {}", path.display());
            Start::Alone(socket)
        }
        Err(error) if error.kind() == ErrorKind::AddrInUse && ask_to_show(path).is_ok() => {
            log::info!("instance: another copy started just now; showing it");
            Start::Shown
        }
        Err(error) => {
            log::warn!("instance: couldn't listen on {}: {error}", path.display());
            Start::Unchecked
        }
    }
}

/// Shows the window whenever another copy asks, for as long as this one runs.
pub fn listen(socket: UnixDatagram, cx: &mut App) {
    let (asks, asked) = async_channel::unbounded::<()>();
    let started = std::thread::Builder::new()
        .name("rockchat-instance".into())
        .spawn(move || {
            let mut buffer = [0; 16];
            while let Ok(length) = socket.recv(&mut buffer) {
                if buffer.get(..length) == Some(SHOW) && asks.send_blocking(()).is_err() {
                    break;
                }
            }
        });
    if let Err(error) = started {
        log::warn!("instance: couldn't start listening: {error}");
        return;
    }
    cx.spawn(async move |cx: &mut AsyncApp| {
        while asked.recv().await.is_ok() {
            log::debug!("instance: started again; showing the window");
            cx.update(crate::tray::open);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{SHOW, Start, listen_or_show, start_at};
    use std::path::PathBuf;

    /// A fresh folder for one test, gone again at the end.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("rockchat-instance-{}-{name}", std::process::id()));
            _ = std::fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_first_listens_and_a_second_asks_it_to_show() {
        let folder = Folder::new("second");
        let path = folder.0.join("data").join("rockchat.sock");
        let Start::Alone(first) = start_at(&path) else {
            panic!("the first copy should listen");
        };
        assert!(matches!(start_at(&path), Start::Shown));
        let mut buffer = [0; 16];
        let length = first.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], SHOW);
    }

    #[test]
    fn two_started_at_once_end_up_as_one() {
        let folder = Folder::new("race");
        std::fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join("rockchat.sock");
        // Both found nobody; the first was quicker to listen...
        let Start::Alone(first) = start_at(&path) else {
            panic!("the first copy should listen");
        };
        // ...so the second, trying to listen now, asks it to show instead.
        assert!(matches!(listen_or_show(&path), Start::Shown));
        let mut buffer = [0; 16];
        let length = first.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..length], SHOW);
    }

    #[test]
    fn a_socket_left_by_a_crash_is_taken_over() {
        let folder = Folder::new("crash");
        std::fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join("rockchat.sock");
        // Bound, then gone without removing its file: as after a crash.
        drop(start_at(&path));
        assert!(path.exists());
        assert!(matches!(start_at(&path), Start::Alone(_)));
    }
}
