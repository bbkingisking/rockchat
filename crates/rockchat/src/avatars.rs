//! People's pictures, ready to draw, kept for the session. One store for
//! the whole workspace; views ask for who they show and redraw when
//! pictures arrive. Each comes from the disk cache if it's there, else from
//! the server, which then fills the cache; a stored picture older than a
//! week is shown and fetched again.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};

use gpui_kit::*;
use rocketchat_api::Session;
use rocketchat_api::avatar::AvatarOf;

use crate::cache::Cache;
use crate::tokio_bridge;

/// The most pixels a picture keeps each way. The server is asked for this
/// size but sometimes sends an upload as it is; anything bigger is shrunk
/// before it's shown or stored, so each person costs about 20 KB at most.
pub const MAX_PIXELS: u32 = FETCH_SIZE;

/// How long a stored picture is good for before it's fetched again.
const MAX_AGE: SignedDuration = SignedDuration::from_hours(24 * 7);

/// Pixels to fetch: twice the 36 shown, for sharp pictures on high-density screens.
const FETCH_SIZE: u32 = 72;

/// One person's picture, as far as we've got fetching it.
enum Avatar {
    Loading {
        _task: Task<()>,
    },
    Loaded(Arc<Image>),
    /// None, or it couldn't be fetched or read: initials stand in.
    Missing,
}

pub struct Avatars {
    session: Session,
    cache: Rc<Cache>,
    /// By username.
    avatars: HashMap<String, Avatar>,
    /// Stored pictures being fetched afresh, shown meanwhile.
    refreshing: HashMap<String, Task<()>>,
}

impl Avatars {
    pub fn new(session: Session, cache: Rc<Cache>) -> Self {
        Self {
            session,
            cache,
            avatars: HashMap::new(),
            refreshing: HashMap::new(),
        }
    }

    /// `username`'s picture, if it's in.
    pub fn image(&self, username: &str) -> Option<Arc<Image>> {
        match self.avatars.get(username) {
            Some(Avatar::Loaded(image)) => Some(image.clone()),
            Some(Avatar::Loading { .. } | Avatar::Missing) | None => None,
        }
    }

    /// Starts fetching the pictures of whoever we haven't tried yet.
    pub fn want<'a>(
        &mut self,
        usernames: impl IntoIterator<Item = &'a str>,
        cx: &mut Context<Self>,
    ) {
        for username in usernames {
            if self.avatars.contains_key(username) {
                continue;
            }
            let username = username.to_owned();
            let avatar = match self.cache.avatar(&username) {
                Some(stored) => {
                    log::debug!("picture of {username}: from the cache");
                    if Timestamp::now().duration_since(stored.fetched_at) > MAX_AGE {
                        log::debug!("picture of {username}: over a week old, fetching afresh");
                        let task = self.fetch(username.clone(), cx);
                        self.refreshing.insert(username.clone(), task);
                    }
                    Avatar::Loaded(decode(Some(&stored.content_type), stored.bytes))
                }
                None => Avatar::Loading {
                    // (Logged when it arrives.)
                    _task: self.fetch(username.clone(), cx),
                },
            };
            self.avatars.insert(username, avatar);
        }
    }

    /// Fetches `username`'s picture afresh, e.g. after you changed your own;
    /// the one shown stays until the new one is in.
    pub fn refetch(&mut self, username: &str, cx: &mut Context<Self>) {
        log::debug!("picture of {username}: fetching afresh, as it changed");
        let task = self.fetch(username.to_owned(), cx);
        if matches!(self.avatars.get(username), Some(Avatar::Loaded(_))) {
            self.refreshing.insert(username.to_owned(), task);
        } else {
            self.avatars
                .insert(username.to_owned(), Avatar::Loading { _task: task });
        }
    }

    fn fetch(&self, username: String, cx: &mut Context<Self>) -> Task<()> {
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let name = username.clone();
            let result = tokio_bridge::run(async move {
                session.avatar(AvatarOf::User(&name), FETCH_SIZE).await
            })
            .await;
            // Decoding and resizing is slow work: off the main thread.
            let result = match result {
                Ok(avatar) => {
                    let fetched = avatar.bytes.len();
                    let (content_type, bytes) = cx
                        .background_spawn(async move {
                            shrink(avatar.content_type.unwrap_or_default(), avatar.bytes)
                        })
                        .await;
                    Ok((fetched, content_type, bytes))
                }
                Err(error) => Err(error),
            };

            _ = this.update(cx, |this, cx| {
                this.refreshing.remove(&username);
                let avatar = match result {
                    Ok((fetched, content_type, bytes)) => {
                        log::debug!(
                            "picture of {username}: fetched {fetched} bytes, keeping {}",
                            bytes.len()
                        );
                        this.cache.save_avatar(&username, &content_type, &bytes);
                        Avatar::Loaded(decode(Some(&content_type), bytes))
                    }
                    // A stored picture stays rather than give way to initials.
                    Err(_) if matches!(this.avatars.get(&username), Some(Avatar::Loaded(_))) => {
                        return;
                    }
                    Err(_) => Avatar::Missing,
                };
                this.avatars.insert(username, avatar);
                cx.notify();
            });
        })
    }
}

/// A picture as GPUI draws it, in the format the server said it sent (a
/// default avatar is often SVG); PNG if it didn't say.
fn decode(content_type: Option<&str>, bytes: Vec<u8>) -> Arc<Image> {
    let format = content_type
        // "image/svg+xml; charset=utf-8": just the type.
        .and_then(|kind| kind.split(';').next())
        .and_then(|kind| ImageFormat::from_mime_type(kind.trim()))
        .unwrap_or(ImageFormat::Png);
    Arc::new(Image::from_bytes(format, bytes))
}

/// A picture at most `MAX_PIXELS` each way: bigger ones are cropped to a
/// centred square (avatars are drawn square) and scaled down, as PNG.
/// Drawings (SVG) stay as they are: they're small and sharp at any size.
/// What can't be read is kept as sent, for GPUI to try.
fn shrink(content_type: String, bytes: Vec<u8>) -> (String, Vec<u8>) {
    if content_type.contains("svg") {
        return (content_type, bytes);
    }
    let Ok(picture) = image::load_from_memory(&bytes) else {
        return (content_type, bytes);
    };
    if picture.width() <= MAX_PIXELS && picture.height() <= MAX_PIXELS {
        return (content_type, bytes);
    }
    let small = picture.resize_to_fill(
        MAX_PIXELS,
        MAX_PIXELS,
        image::imageops::FilterType::Lanczos3,
    );
    let mut png = Vec::new();
    match small.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png) {
        Ok(()) => ("image/png".to_owned(), png),
        Err(_) => (content_type, bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_PIXELS, shrink};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let picture = image::RgbaImage::new(width, height);
        let mut bytes = Vec::new();
        picture
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn big_pictures_are_shrunk_small_ones_kept() {
        let (kind, bytes) = shrink("image/jpeg".into(), png(1000, 600));
        assert_eq!(kind, "image/png");
        let small = image::load_from_memory(&bytes).unwrap();
        assert_eq!((small.width(), small.height()), (MAX_PIXELS, MAX_PIXELS));

        let original = png(48, 48);
        assert_eq!(shrink("image/png".into(), original.clone()).1, original);
        assert_eq!(
            shrink("image/svg+xml".into(), b"<svg/>".to_vec()).1,
            b"<svg/>"
        );
    }
}
