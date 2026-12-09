//! Files waiting in the composer to be sent: picked, dropped or pasted,
//! shown as chips above it until the message goes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::*;

/// A file to send.
#[derive(Clone)]
pub struct Pending {
    pub name: String,
    pub content_type: String,
    pub size: u64,
    source: Source,
}

#[derive(Clone)]
enum Source {
    /// On disk: read when it's sent.
    Path(PathBuf),
    /// Pasted: already in memory.
    Bytes(Arc<Vec<u8>>),
}

impl Pending {
    /// A file on disk; `None` for a folder or something unreadable.
    pub fn from_path(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let name = path.file_name()?.to_string_lossy().into_owned();
        Some(Self {
            content_type: content_type(&name).to_owned(),
            name,
            size: metadata.len(),
            source: Source::Path(path.to_owned()),
        })
    }

    /// A picture from the clipboard, e.g. a screenshot.
    pub fn from_image(image: &Image) -> Self {
        let extension = match image.format {
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Gif => "gif",
            ImageFormat::Webp => "webp",
            ImageFormat::Tiff => "tiff",
            ImageFormat::Bmp => "bmp",
            ImageFormat::Svg => "svg",
            _ => "png",
        };
        Self {
            name: format!("Pasted image.{extension}"),
            content_type: image.format.mime_type().to_owned(),
            size: image.bytes.len() as u64,
            source: Source::Bytes(Arc::new(image.bytes.clone())),
        }
    }

    /// The file's bytes. Blocks on the disk: call off the main thread.
    pub fn read(&self) -> std::io::Result<Vec<u8>> {
        match &self.source {
            Source::Path(path) => std::fs::read(path),
            Source::Bytes(bytes) => Ok(bytes.as_ref().clone()),
        }
    }

    fn is_picture(&self) -> bool {
        self.content_type.starts_with("image/")
    }
}

/// A file's media type from its name's extension; the server may check it
/// against what it allows. Anything unknown is plain bytes.
fn content_type(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

/// Bytes as people say them: "820 KB", "1.2 MB".
pub fn human_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.),
    }
}

/// The files waiting, as chips: icon, name, size, and a button to take
/// one back out (`remove` gets its index).
pub fn chips(
    pending: &[Pending],
    remove: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .pb_2()
        .children(pending.iter().enumerate().map(|(index, file)| {
            let remove = remove.clone();
            let icon = if file.is_picture() {
                IconName::Image
            } else {
                IconName::File
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .max_w(px(260.))
                .pl_2()
                .pr_1()
                .py_1()
                .rounded(px(6.))
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.input)
                .text_sm()
                .child(
                    Icon::new(icon)
                        .size_4()
                        .flex_none()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    div()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(file.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(human_size(file.size)),
                )
                .child(
                    Button::new(("remove-file", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .on_click(move |_, window, cx| remove(index, window, cx)),
                )
        }))
}

#[cfg(test)]
mod tests {
    use super::content_type;

    #[test]
    fn types_from_names() {
        assert_eq!(content_type("Screen Shot.PNG"), "image/png");
        assert_eq!(content_type("report.final.pdf"), "application/pdf");
        assert_eq!(content_type("Makefile"), "application/octet-stream");
    }
}
