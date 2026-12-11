//! What a message carries besides its text: pictures, videos, sound, other
//! files, and quotes of other messages. Read from the server's JSON; fetching
//! the files themselves is [`Session::download`](crate::Session::download).
//!
//! The server's attachments are loosely shaped (integrations add their own),
//! so each field is read on its own: a field of an odd type is skipped, not
//! the whole attachment.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One attachment, by what a client does with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attachment {
    Image(Image),
    Video(File),
    Audio(File),
    /// Anything else uploaded: a PDF, an archive...
    File(File),
    /// Another message, quoted (or a block of text from an integration).
    Quote(Quote),
}

impl Attachment {
    /// Reads one of a message's attachments; `None` if it has nothing a
    /// client could show.
    pub fn from_json(json: &Value) -> Option<Self> {
        let text = |key: &str| {
            json.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let number = |key: &str| json.get(key).and_then(Value::as_u64);
        let file = |url: String, kind: &str| File {
            title: text("title"),
            description: text("description"),
            url,
            content_type: text(&format!("{kind}_type")),
            size: number(&format!("{kind}_size")),
            format: None,
        };

        if let Some(url) = text("image_url") {
            let dimensions = json.get("image_dimensions");
            let side = |key: &str| {
                dimensions
                    .and_then(|d| d.get(key))
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
            };
            // Rocket.Chat links an upload's original from the title; with
            // thumbnails on, `image_url` (and its dimensions) is the
            // thumbnail's. Only an uploaded file, though: bots and webhooks
            // set `title_link` to a web page.
            let original =
                text("title_link").filter(|link| *link != url && link.starts_with("/file-upload/"));
            return Some(Attachment::Image(Image {
                original,
                width: side("width"),
                height: side("height"),
                // A tiny picture as base64, for while the real one loads.
                preview: text("image_preview").and_then(|data| {
                    base64::engine::general_purpose::STANDARD
                        .decode(data.trim())
                        .ok()
                }),
                file: file(url, "image"),
            }));
        }
        if let Some(url) = text("video_url") {
            return Some(Attachment::Video(file(url, "video")));
        }
        if let Some(url) = text("audio_url") {
            return Some(Attachment::Audio(file(url, "audio")));
        }
        if let Some(url) = text("title_link") {
            return Some(Attachment::File(File {
                format: text("format"),
                size: number("size"),
                ..file(url, "file")
            }));
        }
        let quoted = text("text");
        let link = text("message_link");
        if quoted.is_some() || link.is_some() {
            return Some(Attachment::Quote(Quote {
                author: text("author_name"),
                // Quoting a reply copies its text, its own quote's link too.
                text: quoted
                    .map(|quoted| crate::message::without_quote_links(&quoted).to_owned())
                    .unwrap_or_default(),
                message_link: link,
            }));
        }
        None
    }
}

/// A file on the server: its URL is for [`Session::download`](crate::Session::download).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// Usually the file's name.
    pub title: Option<String>,
    /// What the sender wrote with it.
    pub description: Option<String>,
    /// A path on the server (`/file-upload/...`) or a full URL.
    pub url: String,
    /// The media type, e.g. `video/mp4`, if the server says.
    pub content_type: Option<String>,
    /// In bytes, if the server says.
    pub size: Option<u64>,
    /// A short name for the kind of file, e.g. `PDF` or `XLSX`: what the
    /// server says for files other than pictures, videos and sound.
    pub format: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// The picture to show in a message. With thumbnails on (the server's
    /// default), a smaller copy: [`Image::full_url`] is the whole picture.
    pub file: File,
    /// The whole picture, when the server made a smaller copy for `file`
    /// (a thumbnail): the attachment's `title_link`, if it's an upload.
    pub original: Option<String>,
    /// In pixels, if the server says: enough to make room before loading.
    /// Those of `file` (so of the thumbnail, if there is one).
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// A tiny version (a few pixels across, usually JPEG) to show blurred
    /// while the real one loads.
    pub preview: Option<Vec<u8>>,
}

impl Image {
    /// Where the whole picture is: the original, if there's a thumbnail.
    pub fn full_url(&self) -> &str {
        self.original.as_deref().unwrap_or(&self.file.url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub author: Option<String>,
    pub text: String,
    /// A link to the quoted message, if it is one.
    pub message_link: Option<String>,
}

/// A file uploaded to a room ([`Session::upload`](crate::Session::upload))
/// but not sent yet: [`Session::send_upload`](crate::Session::send_upload)
/// sends it, within a day, after which the server forgets it.
#[derive(Debug, Clone, Deserialize)]
pub struct Uploaded {
    #[serde(rename = "_id")]
    pub id: String,
    pub url: String,
}

/// The body of `POST /api/v1/rooms.media/{rid}`.
#[derive(Debug, Deserialize)]
pub(crate) struct UploadResponse {
    pub file: Uploaded,
}

/// What goes with a file when it's sent. All optional.
#[derive(Debug, Clone, Default, Serialize)]
pub struct FileMessage {
    /// The message's text, as with any message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    /// The file's own description, shown with it, per the docs. Servers
    /// have been seen to ignore it (the probe): `msg` is safer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// To send it in a thread: the thread's first message.
    #[serde(rename = "tmid", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// A downloaded file.
#[derive(Debug, Clone)]
pub struct Download {
    /// The media type as the server sent it, e.g. `image/png`.
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_quote_of_a_reply_hides_its_link() {
        let quote = Attachment::from_json(&json!({
            "author_name": "gracem",
            "text": "[ ](https://chat/group/g?msg=1) sounds good",
            "message_link": "https://chat/group/g?msg=2",
        }));
        let Some(Attachment::Quote(quote)) = quote else {
            panic!("not a quote: {quote:?}");
        };
        assert_eq!(quote.text, "sounds good");
    }

    #[test]
    fn reads_each_kind() {
        let image = Attachment::from_json(&json!({
            "title": "photo.png",
            "title_link": "/file-upload/a/photo.png",
            "image_url": "/file-upload/a/photo.png",
            "image_type": "image/png",
            "image_size": 1234,
            "image_dimensions": { "width": 640, "height": 400 },
            "image_preview": "aGVsbG8=",
            "type": "file",
        }));
        let Some(Attachment::Image(image)) = image else {
            panic!("not an image: {image:?}");
        };
        assert_eq!(image.file.url, "/file-upload/a/photo.png");
        assert_eq!(image.file.content_type.as_deref(), Some("image/png"));
        assert_eq!(image.file.size, Some(1234));
        assert_eq!((image.width, image.height), (Some(640), Some(400)));
        assert_eq!(image.preview.as_deref(), Some(&b"hello"[..]));
        // No thumbnail: the picture is the whole picture.
        assert_eq!(image.original, None);
        assert_eq!(image.full_url(), "/file-upload/a/photo.png");

        // With a thumbnail: `image_url` is the small copy, the title the original.
        let thumbnailed = Attachment::from_json(&json!({
            "title": "photo.png",
            "title_link": "/file-upload/a/photo.png",
            "image_url": "/file-upload/t/photo.png",
            "image_dimensions": { "width": 480, "height": 300 },
        }));
        let Some(Attachment::Image(thumbnailed)) = thumbnailed else {
            panic!("not an image: {thumbnailed:?}");
        };
        assert_eq!(thumbnailed.file.url, "/file-upload/t/photo.png");
        assert_eq!(thumbnailed.full_url(), "/file-upload/a/photo.png");

        // A bot's picture, titled with a link to a web page: the picture is
        // the whole picture, the page isn't one.
        let from_a_bot = Attachment::from_json(&json!({
            "title": "Build #42 passed",
            "title_link": "https://ci.example.com/builds/42",
            "image_url": "https://ci.example.com/badge.png",
        }));
        let Some(Attachment::Image(from_a_bot)) = from_a_bot else {
            panic!("not an image: {from_a_bot:?}");
        };
        assert_eq!(from_a_bot.original, None);
        assert_eq!(from_a_bot.full_url(), "https://ci.example.com/badge.png");
        let a_page_here = Attachment::from_json(&json!({
            "title_link": "/channel/general",
            "image_url": "/file-upload/b/chart.png",
        }));
        assert!(matches!(a_page_here, Some(Attachment::Image(i)) if i.original.is_none()));

        let video = Attachment::from_json(&json!({
            "title": "clip.mp4", "video_url": "/file-upload/b/clip.mp4", "video_type": "video/mp4",
        }));
        assert!(
            matches!(video, Some(Attachment::Video(f)) if f.content_type.as_deref() == Some("video/mp4"))
        );

        let file = Attachment::from_json(&json!({
            "title": "report.pdf", "title_link": "/file-upload/c/report.pdf", "format": "PDF", "size": 99,
        }));
        assert!(
            matches!(file, Some(Attachment::File(f)) if f.size == Some(99) && f.format.as_deref() == Some("PDF"))
        );

        let quote = Attachment::from_json(&json!({
            "author_name": "ann", "text": "hello", "message_link": "https://chat/x?msg=1",
        }));
        assert!(matches!(quote, Some(Attachment::Quote(q)) if q.text == "hello"));

        // Nothing to show; odd types are skipped rather than failing.
        assert_eq!(Attachment::from_json(&json!({ "color": "#ff0000" })), None);
        let odd = Attachment::from_json(&json!({ "image_url": "/x.png", "image_size": "big" }));
        assert!(matches!(odd, Some(Attachment::Image(i)) if i.file.size.is_none()));
    }
}
