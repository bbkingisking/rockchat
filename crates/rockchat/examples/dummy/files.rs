//! Made-up attachments and the files behind them. Which kind a message gets
//! comes from its ID, not the dice, so adding this didn't change the rest of
//! the world.
//!
//! Shaped like the real server's (see the probe): a picture has its URL,
//! type, dimensions and a tiny base64 preview, and if it's bigger than
//! 480×360 the URL and dimensions are a thumbnail's (a file of its own, at
//! `/file-upload/{id}-thumb/...`), the title linking the whole picture; a video, its URL and type; a
//! file, a link; a quote, a link to the quoted message. The files are served
//! at `/file-upload/{id}/{name}`, for the login's cookies only, as for real.

use std::io::Cursor;

use base64::Engine as _;
use serde_json::{Value, json};

/// The sizes pictures come in: landscape, portrait, square, and one bigger
/// than any screen bubble.
const SIZES: [(u32, u32); 4] = [(640, 400), (360, 540), (480, 480), (2000, 1200)];

/// The server's default thumbnail size: bigger pictures get a copy within it.
const THUMBNAIL: (u32, u32) = (480, 360);

/// A picture's thumbnail size, if it needs one (as the server: only when
/// it's bigger than the thumbnail).
fn thumbnail((width, height): (u32, u32)) -> Option<(u32, u32)> {
    let scale = (THUMBNAIL.0 as f32 / width as f32).min(THUMBNAIL.1 as f32 / height as f32);
    (scale < 1.).then(|| {
        (
            ((width as f32 * scale).round() as u32).max(1),
            ((height as f32 * scale).round() as u32).max(1),
        )
    })
}

/// FNV-1a: a stable number from a string.
fn hash(text: &str) -> u32 {
    text.bytes()
        .fold(0x811C_9DC5, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

/// The attachment of message `id`. `quoting` is another message to quote:
/// its author's username, text and ID.
pub fn attachment(id: &str, quoting: (&str, &str, &str)) -> Value {
    let base = format!("/file-upload/{id}");
    match hash(id) % 10 {
        0..=5 => {
            let size = SIZES[(hash(id) / 10) as usize % SIZES.len()];
            let url = format!("{base}/photo.png");
            // What the message shows: the thumbnail, if there's one.
            let (shown, (width, height)) = match thumbnail(size) {
                Some(small) => (format!("{base}-thumb/photo.png"), small),
                None => (url.clone(), size),
            };
            json!({
                "type": "file",
                "title": "photo.png",
                "title_link": url,
                "title_link_download": true,
                "image_url": shown,
                "image_type": "image/png",
                "image_dimensions": { "width": width, "height": height },
                "image_preview": base64::engine::general_purpose::STANDARD
                    .encode(picture(id, width / 40, height / 40)),
            })
        }
        6 => json!({
            "type": "file",
            "title": "clip.mp4",
            "title_link": format!("{base}/clip.mp4"),
            "title_link_download": true,
            "video_url": format!("{base}/clip.mp4"),
            "video_type": "video/mp4",
            "video_size": NOT_A_VIDEO.len(),
        }),
        7 | 8 => json!({
            "type": "file",
            "title": "notes.txt",
            "title_link": format!("{base}/notes.txt"),
            "title_link_download": true,
            "format": "TXT",
            "size": NOTES.len(),
        }),
        _ => {
            let (author, text, quoted_id) = quoting;
            json!({
                "author_name": author,
                "text": text,
                "message_link": format!("http://localhost/?msg={quoted_id}"),
            })
        }
    }
}

/// The attachment of a file the user sent, from what was uploaded: a
/// picture (PNGs get their size), video, sound, or any other file.
pub fn uploaded(id: &str, upload: &crate::world::Upload) -> Value {
    // Spaces and such, escaped as the real server does.
    let name: String = upload
        .name
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    let url = format!("/file-upload/{id}/{name}");
    let mut json = json!({
        "type": "file",
        "title": upload.name,
        "title_link": url,
        "title_link_download": true,
    });
    let kind = upload.content_type.split('/').next().unwrap_or_default();
    match kind {
        "image" => {
            json["image_url"] = json!(url);
            json["image_type"] = json!(upload.content_type);
            json["image_size"] = json!(upload.bytes.len());
            let decoder = png::Decoder::new(Cursor::new(&upload.bytes));
            if let Ok(reader) = decoder.read_info() {
                let info = reader.info();
                let size = (info.width, info.height);
                // Bigger than a thumbnail: the message shows one (served by
                // `shrunk`), the title links the whole picture.
                let (width, height) = match thumbnail(size) {
                    Some(small) => {
                        json["image_url"] = json!(format!("/file-upload/{id}-thumb/{name}"));
                        small
                    }
                    None => size,
                };
                json["image_dimensions"] = json!({ "width": width, "height": height });
            }
        }
        "video" | "audio" => {
            json[format!("{kind}_url")] = json!(url);
            json[format!("{kind}_type")] = json!(upload.content_type);
            json[format!("{kind}_size")] = json!(upload.bytes.len());
        }
        _ => {
            let format = upload
                .name
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_uppercase());
            json["format"] = json!(format.unwrap_or_default());
            json["size"] = json!(upload.bytes.len());
        }
    }
    json
}

const NOTES: &str = "Made-up notes from the dummy server.\n";
/// Not a playable video: enough to see a download open in the system's player.
const NOT_A_VIDEO: &[u8] = b"not a real video, from the dummy server\n";

/// The file at `/file-upload/{id}/{name}`: its media type and bytes.
pub fn file(id: &str, name: &str) -> Option<(&'static str, Vec<u8>)> {
    match name {
        "photo.png" => {
            // The thumbnail: the same picture, smaller (same colours: same seed).
            if let Some(original) = id.strip_suffix("-thumb") {
                let size = SIZES[(hash(original) / 10) as usize % SIZES.len()];
                let (width, height) = thumbnail(size)?;
                return Some(("image/png", picture(original, width, height)));
            }
            let (width, height) = SIZES[(hash(id) / 10) as usize % SIZES.len()];
            Some(("image/png", picture(id, width, height)))
        }
        "clip.mp4" => Some(("video/mp4", NOT_A_VIDEO.to_vec())),
        "notes.txt" => Some(("text/plain", NOTES.as_bytes().to_vec())),
        _ => None,
    }
}

/// An uploaded PNG at its thumbnail size (nearest pixel: it's pretend), or
/// `None` if it isn't a PNG bigger than a thumbnail.
pub fn shrunk(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    let (small_width, small_height) = thumbnail((width, height))?;
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut pixels).ok()?;
    let channels = frame.color_type.samples();
    let mut small = Vec::with_capacity((small_width * small_height) as usize * channels);
    for y in 0..small_height {
        for x in 0..small_width {
            let from_x = (x * width / small_width) as usize;
            let from_y = (y * height / small_height) as usize;
            let at = from_y * frame.line_size + from_x * channels;
            small.extend_from_slice(&pixels[at..at + channels]);
        }
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(Cursor::new(&mut png), small_width, small_height);
    encoder.set_color(frame.color_type);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().ok()?.write_image_data(&small).ok()?;
    Some(png)
}

/// A diagonal gradient between two colours picked from `seed`, as PNG.
fn picture(seed: &str, width: u32, height: u32) -> Vec<u8> {
    let (width, height) = (width.max(1), height.max(1));
    let [r, g, b, a] = hash(seed).to_le_bytes();
    let from = [r, g, b].map(|c| 40 + c / 2);
    let to = [g, b, a].map(|c| 90 + c / 2);
    let mut pixels = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let t = (x + y) as f32 / (width + height) as f32;
            for i in 0..3 {
                pixels.push((from[i] as f32 + (to[i] as f32 - from[i] as f32) * t) as u8);
            }
        }
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(Cursor::new(&mut png), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&pixels))
        .expect("a PNG in memory");
    png
}
