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

    fn fetch(&self, username: String, cx: &mut Context<Self>) -> Task<()> {
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let name = username.clone();
            let result = tokio_bridge::run(async move {
                session.avatar(AvatarOf::User(&name), FETCH_SIZE).await
            })
            .await;

            _ = this.update(cx, |this, cx| {
                this.refreshing.remove(&username);
                let avatar = match result {
                    Ok(avatar) => {
                        log::debug!(
                            "picture of {username}: fetched, {} bytes",
                            avatar.bytes.len()
                        );
                        let content_type = avatar.content_type.as_deref().unwrap_or_default();
                        this.cache
                            .save_avatar(&username, content_type, &avatar.bytes);
                        Avatar::Loaded(decode(avatar.content_type.as_deref(), avatar.bytes))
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
