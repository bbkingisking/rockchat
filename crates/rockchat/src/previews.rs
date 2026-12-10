//! Link previews' pictures. They're on the linked sites, not the chat
//! server, so they're fetched directly from there, without any login (the
//! user's credentials only ever go to their own server). Shrunk to a
//! thumbnail on arrival and kept in the cache like attachments' pictures.

use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use gpui_kit::*;
use image::imageops::FilterType;

use crate::cache::{Cache, StoredPicture};
use crate::tokio_bridge;

/// Thumbnails are kept this big each way: twice the size they're drawn.
const PIXELS: u32 = 128;
/// Anything bigger isn't read: a thumbnail doesn't need it.
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// One client for all sites: no cookies, a short timeout, and a plain name
/// rather than anything about the user.
static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent("rockchat (link previews)")
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default()
});

enum Thumbnail {
    Loading { _task: Task<()> },
    Ready(Arc<Image>),
    Missing,
}

pub struct Previews {
    cache: Rc<Cache>,
    /// By the picture's URL.
    thumbnails: HashMap<String, Thumbnail>,
}

impl Previews {
    pub fn new(cache: Rc<Cache>) -> Self {
        Self {
            cache,
            thumbnails: HashMap::new(),
        }
    }

    /// The thumbnail for a preview picture's URL, if it's in.
    pub fn thumbnail(&self, url: &str) -> Option<Arc<Image>> {
        match self.thumbnails.get(url)? {
            Thumbnail::Ready(image) => Some(image.clone()),
            Thumbnail::Loading { .. } | Thumbnail::Missing => None,
        }
    }

    /// Starts fetching the pictures we haven't tried yet.
    pub fn want(&mut self, urls: impl IntoIterator<Item = String>, cx: &mut Context<Self>) {
        for url in urls {
            if self.thumbnails.contains_key(&url) {
                continue;
            }
            let thumbnail = if !(url.starts_with("https://") || url.starts_with("http://")) {
                Thumbnail::Missing
            } else if let Some(stored) = self.cache.picture(&url) {
                log::debug!("preview picture: from the cache");
                Thumbnail::Ready(Arc::new(Image::from_bytes(ImageFormat::Png, stored.bytes)))
            } else {
                Thumbnail::Loading {
                    _task: self.fetch(url.clone(), cx),
                }
            };
            self.thumbnails.insert(url, thumbnail);
        }
    }

    fn fetch(&self, url: String, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let address = url.clone();
            let fetched = tokio_bridge::run(async move { download(&address).await }).await;
            let prepared = match fetched {
                Ok(bytes) => cx.background_spawn(async move { thumbnail(&bytes) }).await,
                Err(why) => {
                    // The site, not the address: the address may say who's talking.
                    log::debug!(
                        "preview picture from {}: {why}",
                        url.split('/').nth(2).unwrap_or("?")
                    );
                    None
                }
            };
            _ = this.update(cx, |this, cx| {
                let thumbnail = match prepared {
                    Some(stored) => {
                        log::debug!("preview picture: {} bytes kept", stored.bytes.len());
                        this.cache.save_picture(&url, &stored);
                        Thumbnail::Ready(Arc::new(Image::from_bytes(
                            ImageFormat::Png,
                            stored.bytes,
                        )))
                    }
                    None => Thumbnail::Missing,
                };
                this.thumbnails.insert(url, thumbnail);
                cx.notify();
            });
        })
    }
}

/// Fetches a picture, refusing what isn't one or is too big.
async fn download(url: &str) -> Result<Vec<u8>, String> {
    let response = CLIENT
        .get(url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let kind = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !kind.starts_with("image/") {
        return Err(format!("not a picture ({kind})"));
    }
    if response
        .content_length()
        .is_some_and(|length| length as usize > MAX_BYTES)
    {
        return Err("too big".into());
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("too big".into());
    }
    Ok(bytes.to_vec())
}

/// A square thumbnail, cropped from the middle, as PNG.
fn thumbnail(bytes: &[u8]) -> Option<StoredPicture> {
    let picture = image::load_from_memory(bytes).ok()?;
    let small = picture.resize_to_fill(PIXELS, PIXELS, FilterType::Lanczos3);
    let mut png = Vec::new();
    small
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(StoredPicture {
        content_type: "image/png".into(),
        bytes: png,
        width: PIXELS,
        height: PIXELS,
    })
}
