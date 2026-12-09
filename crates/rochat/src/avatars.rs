//! People's pictures, fetched once each and kept for the session. One cache
//! for the whole workspace; views ask for who they show and redraw when
//! pictures arrive.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use rocketchat_api::Session;
use rocketchat_api::avatar::AvatarOf;

use crate::tokio_bridge;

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
    /// By username.
    avatars: HashMap<String, Avatar>,
}

impl Avatars {
    pub fn new(session: Session) -> Self {
        Self {
            session,
            avatars: HashMap::new(),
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
            if !self.avatars.contains_key(username) {
                let task = self.fetch(username.to_owned(), cx);
                self.avatars
                    .insert(username.to_owned(), Avatar::Loading { _task: task });
            }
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

            let avatar = match result {
                Ok(avatar) => {
                    // The server says what it sent; a default avatar is often SVG.
                    let format = avatar
                        .content_type
                        .as_deref()
                        // "image/svg+xml; charset=utf-8": just the type.
                        .and_then(|kind| kind.split(';').next())
                        .and_then(|kind| ImageFormat::from_mime_type(kind.trim()))
                        .unwrap_or(ImageFormat::Png);
                    Avatar::Loaded(Arc::new(Image::from_bytes(format, avatar.bytes)))
                }
                Err(_) => Avatar::Missing,
            };
            _ = this.update(cx, |this, cx| {
                this.avatars.insert(username, avatar);
                cx.notify();
            });
        })
    }
}
