//! The server's custom emoji: the list (names and aliases), and their
//! pictures, fetched as messages need them. Pictures are shrunk to emoji
//! size on arrival and kept in the cache: a still one, and for those that
//! move, an animated GIF (from animated GIFs and WebPs).

use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;
use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, DynamicImage, Frame, RgbaImage, imageops};
use rocketchat_api::Session;
use rocketchat_api::markup::CustomEmoji;

use crate::cache::{Cache, StoredEmoji};
use crate::formatting::EmojiPicture;
use crate::tokio_bridge;

/// Pictures are kept this big each way: twice the size they're drawn in
/// text, for sharp edges on Retina screens.
const PIXELS: u32 = 48;
/// An animation with more frames than this keeps only its still picture.
const MAX_FRAMES: usize = 400;

enum Picture {
    Loading {
        _task: Task<()>,
    },
    Ready(EmojiPicture),
    /// Couldn't be fetched or read: shown as `:name:`.
    Missing,
}

pub struct CustomEmojis {
    session: Session,
    cache: Rc<Cache>,
    /// By name and by each alias.
    by_name: HashMap<String, Arc<CustomEmoji>>,
    /// By the emoji's own name (not an alias).
    pictures: HashMap<String, Picture>,
    _load: Option<Task<()>>,
}

impl CustomEmojis {
    pub fn new(session: Session, cache: Rc<Cache>) -> Self {
        Self {
            session,
            cache,
            by_name: HashMap::new(),
            pictures: HashMap::new(),
            _load: None,
        }
    }

    fn set_list(&mut self, list: Vec<CustomEmoji>) {
        self.by_name.clear();
        for emoji in list {
            let emoji = Arc::new(emoji);
            for name in std::iter::once(&emoji.name).chain(&emoji.aliases) {
                self.by_name.insert(name.clone(), emoji.clone());
            }
        }
    }

    /// The stored list, until the fresh one comes (if it hasn't).
    pub fn use_stored(&mut self, cx: &mut Context<Self>) {
        if !self.by_name.is_empty() {
            return;
        }
        if let Some(list) = self.cache.custom_emoji() {
            log::debug!("custom emoji: {} from the cache", list.len());
            self.set_list(list);
            cx.notify();
        }
    }

    /// Fetches the list from the server.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        self._load = Some(cx.spawn(async move |this, cx| {
            let result = tokio_bridge::run(async move { session.custom_emojis().await }).await;
            _ = this.update(cx, |this, cx| match result {
                Ok(list) => {
                    log::debug!("custom emoji: {} from the server", list.len());
                    this.cache.save_custom_emoji(&list);
                    this.set_list(list);
                    cx.notify();
                }
                Err(error) => log::warn!("couldn't fetch the custom emoji: {error}"),
            });
        }));
    }

    /// The server's emoji by name, each with its aliases, sorted by name.
    pub fn names(&self) -> Vec<(String, Vec<String>)> {
        let mut names: Vec<(String, Vec<String>)> = self
            .by_name
            .iter()
            // Each once, under its own name rather than an alias.
            .filter(|(key, emoji)| **key == emoji.name)
            .map(|(_, emoji)| (emoji.name.clone(), emoji.aliases.clone()))
            .collect();
        names.sort();
        names
    }

    /// Whether `code` (from `:code:`) is one of the server's.
    pub fn is_custom(&self, code: &str) -> bool {
        self.by_name.contains_key(code)
    }

    /// `code`'s picture, if it's in.
    pub fn picture(&self, code: &str) -> Option<EmojiPicture> {
        let emoji = self.by_name.get(code)?;
        match self.pictures.get(&emoji.name)? {
            Picture::Ready(picture) => Some(picture.clone()),
            Picture::Loading { .. } | Picture::Missing => None,
        }
    }

    /// Starts fetching the pictures of these codes, if they're custom
    /// emoji we haven't tried yet.
    pub fn want(&mut self, codes: impl IntoIterator<Item = String>, cx: &mut Context<Self>) {
        for code in codes {
            let Some(emoji) = self.by_name.get(&code).cloned() else {
                continue;
            };
            if self.pictures.contains_key(&emoji.name) {
                continue;
            }
            let picture = match self.cache.emoji_picture(&emoji.name) {
                Some(stored) => {
                    log::debug!("emoji {}: from the cache", emoji.name);
                    Picture::Ready(to_picture(stored))
                }
                None => Picture::Loading {
                    _task: self.fetch(emoji.clone(), cx),
                },
            };
            self.pictures.insert(emoji.name.clone(), picture);
        }
    }

    fn fetch(&self, emoji: Arc<CustomEmoji>, cx: &mut Context<Self>) -> Task<()> {
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let path = emoji.path();
            let result = tokio_bridge::run(async move { session.download_path(&path).await }).await;
            let prepared = match result {
                Ok(file) => {
                    let fetched = file.bytes.len();
                    let extension = emoji.extension.clone();
                    let prepared = cx
                        .background_spawn(async move {
                            prepare(&extension, file.content_type.as_deref(), &file.bytes)
                        })
                        .await;
                    log::debug!(
                        "emoji {}: fetched {fetched} bytes, {}",
                        emoji.name,
                        match &prepared {
                            Some(p) => format!(
                                "keeping {} (still) + {} (animated)",
                                p.still.len(),
                                p.animated.as_ref().map_or(0, Vec::len)
                            ),
                            None => "couldn't read it".to_owned(),
                        }
                    );
                    prepared
                }
                Err(error) => {
                    log::debug!("emoji {}: couldn't fetch it: {error}", emoji.name);
                    None
                }
            };
            _ = this.update(cx, |this, cx| {
                let picture = match prepared {
                    Some(stored) => {
                        this.cache.save_emoji_picture(&emoji.name, &stored);
                        Picture::Ready(to_picture(stored))
                    }
                    None => Picture::Missing,
                };
                this.pictures.insert(emoji.name.clone(), picture);
                cx.notify();
            });
        })
    }
}

fn to_picture(stored: StoredEmoji) -> EmojiPicture {
    let format = if stored.still_format == "svg" {
        ImageFormat::Svg
    } else {
        ImageFormat::Png
    };
    EmojiPicture {
        still: Arc::new(Image::from_bytes(format, stored.still)),
        animated: stored
            .animated
            .map(|gif| Arc::new(Image::from_bytes(ImageFormat::Gif, gif))),
    }
}

/// Shrinks a picture to emoji size: a still PNG (SVGs stay as they are),
/// and an animated GIF if it moves. `None` if it can't be read.
pub fn prepare(extension: &str, content_type: Option<&str>, bytes: &[u8]) -> Option<StoredEmoji> {
    let kind = content_type.unwrap_or("").to_ascii_lowercase();
    let extension = extension.to_ascii_lowercase();
    if extension == "svg" || kind.contains("svg") {
        return Some(StoredEmoji {
            still_format: "svg".into(),
            still: bytes.to_vec(),
            animated: None,
        });
    }
    let frames = if extension == "gif" || kind.contains("gif") {
        GifDecoder::new(Cursor::new(bytes))
            .ok()
            .and_then(|decoder| frames(decoder.into_frames()))
    } else if extension == "webp" || kind.contains("webp") {
        WebPDecoder::new(Cursor::new(bytes))
            .ok()
            .filter(|decoder| decoder.has_animation())
            .and_then(|decoder| frames(decoder.into_frames()))
    } else {
        None
    };
    if let Some(frames) = frames {
        let still = png(&DynamicImage::ImageRgba8(frames[0].buffer().clone()))?;
        let mut gif = Vec::new();
        {
            let mut encoder = GifEncoder::new_with_speed(&mut gif, 10);
            encoder.set_repeat(Repeat::Infinite).ok()?;
            encoder.encode_frames(frames).ok()?;
        }
        return Some(StoredEmoji {
            still_format: "png".into(),
            still,
            animated: Some(gif),
        });
    }
    let picture = image::load_from_memory(bytes).ok()?;
    let picture = if picture.width() > PIXELS || picture.height() > PIXELS {
        picture.resize(PIXELS, PIXELS, imageops::FilterType::Lanczos3)
    } else {
        picture
    };
    Some(StoredEmoji {
        still_format: "png".into(),
        still: png(&picture)?,
        animated: None,
    })
}

/// An animation's frames, shrunk; `None` for one frame (it doesn't move),
/// too many, or what can't be read.
fn frames(frames: image::Frames<'_>) -> Option<Vec<Frame>> {
    let frames: Vec<Frame> = frames.take(MAX_FRAMES + 1).collect::<Result<_, _>>().ok()?;
    if frames.len() < 2 || frames.len() > MAX_FRAMES {
        return None;
    }
    Some(
        frames
            .into_iter()
            .map(|frame| {
                let delay = frame.delay();
                Frame::from_parts(shrink(frame.into_buffer()), 0, 0, delay)
            })
            .collect(),
    )
}

/// At most `PIXELS` each way, keeping its shape.
fn shrink(buffer: RgbaImage) -> RgbaImage {
    let (width, height) = buffer.dimensions();
    if width <= PIXELS && height <= PIXELS {
        return buffer;
    }
    let scale = PIXELS as f32 / width.max(height) as f32;
    let (w, h) = (
        ((width as f32 * scale).round() as u32).max(1),
        ((height as f32 * scale).round() as u32).max(1),
    );
    imageops::resize(&buffer, w, h, imageops::FilterType::Triangle)
}

fn png(picture: &DynamicImage) -> Option<Vec<u8>> {
    let mut png = Vec::new();
    picture
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::{PIXELS, prepare};
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame, Rgba, RgbaImage};

    #[test]
    fn big_pictures_shrink() {
        let picture = RgbaImage::from_pixel(200, 100, Rgba([255, 0, 0, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(picture)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let stored = prepare("png", Some("image/png"), &png).unwrap();
        let small = image::load_from_memory(&stored.still).unwrap();
        assert_eq!((small.width(), small.height()), (PIXELS, PIXELS / 2));
        assert!(stored.animated.is_none());
        assert!(prepare("png", None, b"not a picture").is_none());
    }

    #[test]
    fn animations_stay_animated() {
        let mut gif = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut gif);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            let frames = [[255, 0, 0, 255], [0, 0, 255, 255]].map(|colour| {
                Frame::from_parts(
                    RgbaImage::from_pixel(120, 120, Rgba(colour)),
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                )
            });
            encoder.encode_frames(frames).unwrap();
        }
        let stored = prepare("gif", Some("image/gif"), &gif).unwrap();
        let animated = stored.animated.expect("still animated");
        let small = image::load_from_memory(&animated).unwrap();
        assert_eq!(small.width(), PIXELS);
        assert_eq!(
            image::load_from_memory(&stored.still).unwrap().width(),
            PIXELS
        );
    }
}
