//! Attachments as the timeline shows them:
//! - pictures in the bubble, downloaded once, shrunk, kept for the session,
//!   with the server's tiny preview standing in while they load;
//! - videos, sound and other files as cards that open in the system's app;
//! - quotes of other messages;
//! - the full-size picture viewer, a dialog over the window;
//! - and saving any of them where the user picks (`save_as`).
//!
//! One store for the whole workspace, like the avatars: the room view asks
//! for the pictures of what's loaded and redraws as they arrive.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rocketchat_api::Session;
use rocketchat_api::attachment::{self, Attachment, File};
use rocketchat_api::message::Message;

use crate::cache::{self, Cache, StoredPicture};
use crate::tokio_bridge;
use crate::uploads::human_size;

/// The most a picture takes in a bubble, on its longest side.
const SHOWN: f32 = 320.;
/// What's kept of a picture for its bubble, on its longest side: twice what
/// it's shown at, for Retina screens.
const KEPT: u32 = 720;
/// The most kept of a picture in the viewer: a whole photo, but not one
/// that would take hundreds of megabytes decoded.
const KEPT_FULL: u32 = 4096;
/// The size assumed until a picture arrives, when the server doesn't say.
const UNSIZED: (u32, u32) = (240, 180);

pub struct Attachments {
    session: Session,
    cache: Rc<Cache>,
    /// The pictures for bubbles, by URL.
    pictures: HashMap<String, Picture>,
    /// Files being downloaded to open, by URL.
    opening: HashMap<String, Task<()>>,
    /// Files that couldn't be downloaded, by URL; a click tries again.
    failed: HashSet<String>,
}

pub enum Picture {
    Loading { _task: Task<()> },
    Loaded(Prepared),
    Failed,
}

/// A picture ready to draw, and its size in pixels.
#[derive(Clone)]
pub struct Prepared {
    image: Arc<Image>,
    width: u32,
    height: u32,
}

impl Prepared {
    fn to_stored(&self) -> StoredPicture {
        StoredPicture {
            content_type: self.image.format.mime_type().to_owned(),
            bytes: self.image.bytes.clone(),
            width: self.width,
            height: self.height,
        }
    }

    /// `None` for a kind of picture this rockchat doesn't draw.
    fn from_stored(stored: StoredPicture) -> Option<Self> {
        let format = match stored.content_type.as_str() {
            "image/png" => ImageFormat::Png,
            "image/jpeg" => ImageFormat::Jpeg,
            "image/gif" => ImageFormat::Gif,
            "image/webp" => ImageFormat::Webp,
            _ => return None,
        };
        Some(Self {
            image: Arc::new(Image::from_bytes(format, stored.bytes)),
            width: stored.width,
            height: stored.height,
        })
    }
}

impl Attachments {
    pub fn new(session: Session, cache: Rc<Cache>) -> Self {
        Self {
            session,
            cache,
            pictures: HashMap::new(),
            opening: HashMap::new(),
            failed: HashSet::new(),
        }
    }

    /// Starts downloading the pictures of these messages that aren't
    /// already here (or tried).
    pub fn want<'a>(
        &mut self,
        messages: impl IntoIterator<Item = &'a Message>,
        cx: &mut Context<Self>,
    ) {
        for message in messages {
            for attachment in message.attachments() {
                let Attachment::Image(image) = attachment else {
                    continue;
                };
                let url = image.file.url;
                if self.pictures.contains_key(&url) {
                    continue;
                }
                // Uploads never change: a stored copy is as good as new.
                if let Some(stored) = self.cache.picture(&url).and_then(Prepared::from_stored) {
                    log::debug!("picture {url}: from the cache");
                    self.pictures.insert(url, Picture::Loaded(stored));
                    continue;
                }
                let task = self.fetch(url.clone(), cx);
                self.pictures.insert(url, Picture::Loading { _task: task });
            }
        }
    }

    fn fetch(&self, url: String, cx: &mut Context<Self>) -> Task<()> {
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let wanted = url.clone();
            let download = tokio_bridge::run(async move { session.download(&wanted).await }).await;
            let prepared = match download {
                Ok(download) => {
                    let size = download.bytes.len();
                    let prepared = cx
                        .background_spawn(async move { prepare(download.bytes, KEPT) })
                        .await;
                    log::debug!(
                        "picture {url}: {size} bytes, usable: {}",
                        prepared.is_some()
                    );
                    prepared
                }
                Err(error) => {
                    log::warn!("couldn't download a picture: {error}");
                    None
                }
            };
            _ = this.update(cx, |this, cx| {
                if let Some(prepared) = &prepared {
                    this.cache.save_picture(&url, &prepared.to_stored());
                }
                let picture = prepared.map_or(Picture::Failed, Picture::Loaded);
                this.pictures.insert(url, picture);
                cx.notify();
            });
        })
    }

    /// The picture at `url` if it has arrived.
    fn prepared(&self, url: &str) -> Option<&Prepared> {
        match self.pictures.get(url) {
            Some(Picture::Loaded(prepared)) => Some(prepared),
            _ => None,
        }
    }

    /// Whether a picture without a size from the server has arrived since
    /// `messages` were laid out: their rows have a new height.
    pub fn sized_any(&self, messages: &[Message]) -> bool {
        messages
            .iter()
            .flat_map(Message::attachments)
            .any(|a| match a {
                Attachment::Image(image) => {
                    (image.width.is_none() || image.height.is_none())
                        && self.prepared(&image.file.url).is_some()
                }
                _ => false,
            })
    }

    /// Opens a file in the system's app for it, downloading it first into
    /// the cache's folder (or finding it there).
    /// Where a file is kept once downloaded to open: the cache's folder
    /// (which goes when logging out), or if it isn't open, a temporary one.
    /// Returns the folder and the file's path in it.
    fn kept_at(&self, file: &File) -> (std::path::PathBuf, std::path::PathBuf) {
        let folder = self
            .cache
            .files_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("rockchat"));
        let name = file.title.as_deref().unwrap_or("file");
        let path = folder.join(format!(
            "{:016x}-{}",
            cache::fnv1a(&file.url),
            safe_name(name)
        ));
        (folder, path)
    }

    fn open_file(&mut self, file: &File, cx: &mut Context<Self>) {
        if self.opening.contains_key(&file.url) {
            return;
        }
        let (folder, path) = self.kept_at(file);
        if path.exists() {
            log::debug!("opening {path:?}, downloaded before");
            return cx.open_with_system(&path);
        }

        self.failed.remove(&file.url);
        let session = self.session.clone();
        let url = file.url.clone();
        let task = cx.spawn(async move |this, cx| {
            let wanted = url.clone();
            let download = tokio_bridge::run(async move { session.download(&wanted).await }).await;
            let saved = match download {
                Ok(download) => {
                    let path = path.clone();
                    cx.background_spawn(async move {
                        std::fs::create_dir_all(&folder)?;
                        std::fs::write(&path, download.bytes)
                    })
                    .await
                    .map_err(|error| error.to_string())
                }
                Err(error) => Err(error.to_string()),
            };
            _ = this.update(cx, |this, cx| {
                this.opening.remove(&url);
                match saved {
                    Ok(()) => {
                        log::debug!("opening {path:?}");
                        cx.open_with_system(&path);
                    }
                    Err(error) => {
                        log::warn!("couldn't download a file to open: {error}");
                        this.failed.insert(url);
                    }
                }
                cx.notify();
            });
        });
        self.opening.insert(file.url.clone(), task);
        cx.notify();
    }
}

/// The name the save dialog suggests: the file's own, as far as a file
/// name can be (no folders, no control characters); the user can change it.
/// Unlike `safe_name`, `@`, `:` and the like stay.
fn suggested_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim().trim_start_matches('.');
    if name.is_empty() {
        "file".to_owned()
    } else {
        name.to_owned()
    }
}

/// A file name that's safe on any disk: no folders, nothing odd.
fn safe_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "._- ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_start_matches('.');
    if name.is_empty() {
        "file".to_owned()
    } else {
        name.chars().take(100).collect()
    }
}

/// A picture ready to draw, at most `max` pixels on its longest side. Kept
/// as sent if small enough (and GIFs always, so they keep moving); else
/// scaled down, as PNG. `None` if it isn't a picture GPUI can draw.
fn prepare(bytes: Vec<u8>, max: u32) -> Option<Prepared> {
    let format = image::guess_format(&bytes).ok()?;
    let drawn = match format {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::Gif => ImageFormat::Gif,
        image::ImageFormat::WebP => ImageFormat::Webp,
        _ => return None,
    };
    let picture = image::load_from_memory_with_format(&bytes, format).ok()?;
    let (width, height) = (picture.width(), picture.height());
    if (width <= max && height <= max) || format == image::ImageFormat::Gif {
        return Some(Prepared {
            image: Arc::new(Image::from_bytes(drawn, bytes)),
            width,
            height,
        });
    }
    let small = picture.resize(max, max, image::imageops::FilterType::Lanczos3);
    let mut png = Vec::new();
    small
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(Prepared {
        image: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
        width: small.width(),
        height: small.height(),
    })
}

/// The server's tiny preview, to draw blown up (and so blurred) until the
/// picture comes. Usually JPEG.
fn preview(image: &attachment::Image) -> Option<Arc<Image>> {
    let bytes = image.preview.as_ref()?;
    let format = match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::Gif => ImageFormat::Gif,
        image::ImageFormat::WebP => ImageFormat::Webp,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(format, bytes.clone())))
}

/// The size to draw `width`×`height` at, fitting within `max_width`×`max_height`
/// and never larger than it is.
fn fit(width: u32, height: u32, max_width: f32, max_height: f32) -> (f32, f32) {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (max_width / width).min(max_height / height).min(1.);
    (width * scale, height * scale)
}

/// A message's attachments as they go in its bubble.
pub struct Rendered {
    /// Quoted messages: above the text, which answers them.
    pub quotes: Vec<AnyElement>,
    /// Pictures and files, with what was written about them: below it.
    pub files: Vec<AnyElement>,
    /// How many couldn't be understood.
    pub unknown: usize,
}

/// What saving a picture saves: the whole picture, not the thumbnail.
fn whole_file(image: &attachment::Image) -> File {
    File {
        url: image.full_url().to_owned(),
        ..image.file.clone()
    }
}

/// A message's first attachment that can be saved: a picture (the whole
/// one), video, sound or other file. Quotes can't.
pub fn first_file(message: &Message) -> Option<File> {
    message
        .attachments()
        .into_iter()
        .find_map(|attachment| match attachment {
            Attachment::Image(image) => Some(whole_file(&image)),
            Attachment::Video(file) | Attachment::Audio(file) | Attachment::File(file) => {
                Some(file)
            }
            Attachment::Quote(_) => None,
        })
}

/// Saves a file where the user picks, in the system's save dialog (starting
/// in Downloads): a copy of the one opened before if there is one, else
/// downloaded. A notice says where it went, with a way to show it there.
pub fn save_as(file: File, store: Entity<Attachments>, window: &mut Window, cx: &mut App) {
    let name = suggested_name(file.title.as_deref().unwrap_or("file"));
    let start = dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir);
    let (session, kept) = {
        let store = store.read(cx);
        (store.session.clone(), store.kept_at(&file).1)
    };
    log::debug!("save as: asking where to save {}", file.url);
    let chosen = cx.prompt_for_new_path(&start, Some(&name));
    window
        .spawn(cx, async move |cx| {
            let path = match chosen.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => {
                    log::debug!("save as: cancelled");
                    return;
                }
                Ok(Err(error)) => {
                    log::warn!("save as: no save dialog: {error}");
                    _ = cx.update(|window, cx| {
                        window.push_notification(
                            Notification::error(format!("Couldn't open a save dialog: {error}")),
                            cx,
                        )
                    });
                    return;
                }
            };
            let saved = if kept.exists() {
                log::debug!("save as: copying the copy opened before, {kept:?}");
                let (from, to) = (kept, path.clone());
                cx.background_spawn(async move { std::fs::copy(from, to).map(drop) })
                    .await
                    .map_err(|error| error.to_string())
            } else {
                log::debug!("save as: downloading {}", file.url);
                let url = file.url.clone();
                match tokio_bridge::run(async move { session.download(&url).await }).await {
                    Ok(download) => {
                        let to = path.clone();
                        cx.background_spawn(async move { std::fs::write(to, download.bytes) })
                            .await
                            .map_err(|error| error.to_string())
                    }
                    Err(error) => Err(error.to_string()),
                }
            };
            _ = cx.update(|window, cx| match saved {
                Ok(()) => {
                    log::debug!("save as: saved {path:?}");
                    let shown = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let folder = path.clone();
                    window.push_notification(
                        Notification::success(format!("Saved {shown}"))
                            .action(move |_, _, _| {
                                let folder = folder.clone();
                                Button::new("show-saved")
                                    .ghost()
                                    .label("Show in folder")
                                    .on_click(move |_, _, cx| cx.reveal_path(&folder))
                            })
                            .autohide(true),
                        cx,
                    );
                }
                Err(error) => {
                    log::warn!("save as: couldn't save {path:?}: {error}");
                    window.push_notification(
                        Notification::error(format!("Couldn't save it: {error}")),
                        cx,
                    );
                }
            });
        })
        .detach();
}

/// Opens a message's first attachment that opens: a picture in the viewer,
/// anything else uploaded in the system's app for it. Says whether there
/// was one. (Vim mode's `o`.)
pub fn open_first(
    message: &Message,
    store: &Entity<Attachments>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    for attachment in message.attachments() {
        match attachment {
            Attachment::Image(image) => {
                show_full(image, store.clone(), window, cx);
                return true;
            }
            Attachment::Video(file) | Attachment::Audio(file) | Attachment::File(file) => {
                store.update(cx, |store, cx| store.open_file(&file, cx));
                return true;
            }
            Attachment::Quote(_) => {}
        }
    }
    false
}

pub fn render(message: &Message, store: &Entity<Attachments>, cx: &App) -> Rendered {
    let attachments = message.attachments();
    let unknown = message.attachment_count() - attachments.len();
    let mut quotes = Vec::new();
    let mut elements = Vec::new();
    for (index, attachment) in attachments.into_iter().enumerate() {
        let id = ElementId::Name(format!("{}-{index}", message.id).into());
        let description = match &attachment {
            Attachment::Image(image) => image.file.description.clone(),
            Attachment::Video(file) | Attachment::Audio(file) | Attachment::File(file) => {
                file.description.clone()
            }
            Attachment::Quote(_) => None,
        };
        elements.push(match attachment {
            Attachment::Quote(quote) => {
                quotes.push(quote_block(quote, cx));
                continue;
            }
            Attachment::Image(image) => picture(id, image, store, cx),
            Attachment::Video(file) => card(id, file, IconName::Film, "Video", store, cx),
            Attachment::Audio(file) => card(id, file, IconName::Music, "Audio", store, cx),
            Attachment::File(file) => {
                let icon = file_icon(file.format.as_deref());
                card(id, file, icon, "File", store, cx)
            }
        });
        // What the sender wrote with it.
        if let Some(description) = description {
            elements.push(div().child(description).into_any_element());
        }
    }
    Rendered {
        quotes,
        files: elements,
        unknown,
    }
}

/// A picture in a bubble: its own size up to `SHOWN`, kept to its shape as
/// the bubble narrows. Clicking it opens the viewer.
fn picture(
    id: ElementId,
    image: attachment::Image,
    store: &Entity<Attachments>,
    cx: &App,
) -> AnyElement {
    let prepared = store.read(cx).prepared(&image.file.url).cloned();
    let (width, height) = match (image.width, image.height, &prepared) {
        (Some(width), Some(height), _) => (width, height),
        (_, _, Some(prepared)) => (prepared.width, prepared.height),
        _ => UNSIZED,
    };
    let (shown_width, _) = fit(width, height, SHOWN, SHOWN);
    let drawn = prepared.map(|p| p.image).or_else(|| preview(&image));
    let store = store.clone();
    // An animated GIF keeps its place in the animation by this id.
    let moving_id = ElementId::Name(format!("{id:?}-picture").into());
    div()
        .id(id)
        .my_1()
        .w(px(shown_width))
        .max_w_full()
        .aspect_ratio(width.max(1) as f32 / height.max(1) as f32)
        .rounded(px(8.))
        .overflow_hidden()
        .bg(black().opacity(0.15))
        .cursor_pointer()
        .when_some(drawn, |frame, drawn| {
            frame.child(
                img(drawn)
                    .id(moving_id)
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
        })
        .on_click(move |_, window, cx| show_full(image.clone(), store.clone(), window, cx))
        .into_any_element()
}

/// A file's icon by its format, as the server names it (`PDF`, `ZIP`...).
fn file_icon(format: Option<&str>) -> IconName {
    match format.map(str::to_ascii_uppercase).as_deref() {
        Some("ZIP" | "RAR" | "7Z" | "TAR" | "GZ" | "TGZ" | "BZ2" | "XZ") => IconName::FileArchive,
        Some("XLS" | "XLSX" | "CSV" | "ODS" | "NUMBERS") => IconName::FileSpreadsheet,
        Some("PDF" | "DOC" | "DOCX" | "TXT" | "MD" | "RTF" | "ODT" | "PAGES") => IconName::FileText,
        _ => IconName::File,
    }
}

/// A file as a card: icon, name, and what it is; clicking downloads it and
/// opens it in the system's app for it.
fn card(
    id: ElementId,
    file: File,
    icon: IconName,
    kind: &str,
    store: &Entity<Attachments>,
    cx: &App,
) -> AnyElement {
    let attachments = store.read(cx);
    let detail = if attachments.opening.contains_key(&file.url) {
        "Opening…".to_owned()
    } else if attachments.failed.contains(&file.url) {
        "Couldn't download it; click to try again".to_owned()
    } else {
        let what = file.format.clone().unwrap_or_else(|| kind.to_owned());
        match file.size {
            Some(size) => format!("{what} · {}", human_size(size)),
            None => what,
        }
    };
    let name = file.title.clone().unwrap_or_else(|| kind.to_owned());
    let store = store.clone();
    div()
        .id(id)
        .my_1()
        .flex()
        .items_center()
        .gap_3()
        .min_w_0()
        .px_3()
        .py_2()
        .rounded(px(8.))
        // Darker than the bubble, whichever colour it is.
        .bg(black().opacity(0.15))
        .hover(|card| card.bg(black().opacity(0.25)))
        .cursor_pointer()
        .child(Icon::new(icon).size_5().flex_none())
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(name),
                )
                .child(div().text_xs().opacity(0.7).child(detail)),
        )
        .on_click(move |_, _, cx| store.update(cx, |store, cx| store.open_file(&file, cx)))
        .into_any_element()
}

/// Another message, quoted: a bar in the accent colour, who, and a few
/// lines of what they wrote.
fn quote_block(quote: attachment::Quote, cx: &App) -> AnyElement {
    // A quote of a message that was only a quote itself: nothing to show.
    let text = match quote.text.trim() {
        "" => "A quote".to_owned(),
        _ => quote.text,
    };
    let block = quote_box(quote.author.map(Into::into), text.into(), cx);
    // Clicking goes to the quoted message, in whichever room it is.
    match quote.message_link {
        Some(link) => block
            .id(ElementId::Name(format!("quote-{link}").into()))
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                crate::workspace::open_message_link(link.clone(), window, cx)
            })
            .into_any_element(),
        None => block.into_any_element(),
    }
}

/// A quote's look: a bar on the left, the author, a few lines of text.
/// Also how a thread reply shows the message it answers.
pub fn quote_box(author: Option<SharedString>, text: SharedString, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .my_1()
        .min_w_0()
        .pl_2()
        .border_l_2()
        .border_color(theme.primary)
        .flex()
        .flex_col()
        .when_some(author, |block, author| {
            block.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.primary)
                    .child(author),
            )
        })
        .child(
            div()
                .text_sm()
                .opacity(0.8)
                .line_clamp(3)
                // A long link in it is cut, not left to stretch the bubble.
                .overflow_hidden()
                .child(text),
        )
}

/// Shows a picture full size in a dialog: what the bubble has (or the
/// preview) at once, the whole picture as it arrives: the original, not
/// the server's thumbnail the bubble shows. Escape or a click outside
/// closes it.
fn show_full(
    image: attachment::Image,
    store: Entity<Attachments>,
    window: &mut Window,
    cx: &mut App,
) {
    let session = store.read(cx).session.clone();
    // Behind a thumbnail: the whole picture's size, if it's been seen before
    // (the message only says the thumbnail's). Kept once the viewer has it.
    let cache = image
        .original
        .is_some()
        .then(|| store.read(cx).cache.clone());
    let remembered = cache
        .as_ref()
        .and_then(|cache| cache.original_size(image.full_url()));
    if let Some((width, height)) = remembered {
        log::debug!("viewer: the whole picture is {width}×{height}, as seen before");
    }
    let viewer = cx.new(|cx| Viewer::new(session, image.full_url().to_owned(), cache, cx));
    window.open_dialog(cx, move |dialog, window, cx| {
        let whole = viewer.read(cx).full.clone();
        let full = whole
            .clone()
            .or_else(|| store.read(cx).prepared(&image.file.url).cloned());
        // The whole picture's own size once it's here: the message's is the
        // thumbnail's, and a picture is never drawn larger than it is.
        let (width, height) = match (&whole, remembered, image.width, image.height, &full) {
            (Some(whole), ..) => (whole.width, whole.height),
            (None, Some(remembered), ..) => remembered,
            (None, None, Some(width), Some(height), _) => (width, height),
            (None, None, _, _, Some(full)) => (full.width, full.height),
            _ => UNSIZED,
        };
        let viewport = window.viewport_size();
        // Room for the dialog's padding and the caption.
        let (shown_width, shown_height) = fit(
            width,
            height,
            f32::from(viewport.width) * 0.9 - 32.,
            f32::from(viewport.height) * 0.8 - 40.,
        );
        let drawn = full.map(|p| p.image).or_else(|| preview(&image));
        let caption = image.file.title.clone().unwrap_or_default();
        let (saved, save_store) = (whole_file(&image), store.clone());
        dialog
            .font(crate::fonts::ui(cx))
            .close_button(false)
            .w(px(shown_width + 32.))
            .content(move |content, _, cx| {
                content
                    .child(
                        div().flex().justify_center().child(
                            div()
                                .w(px(shown_width))
                                .h(px(shown_height))
                                .rounded(px(8.))
                                .overflow_hidden()
                                .bg(black().opacity(0.15))
                                .when_some(drawn.clone(), |frame, drawn| {
                                    frame.child(
                                        img(drawn)
                                            .id("full-picture")
                                            .size_full()
                                            .object_fit(ObjectFit::Contain),
                                    )
                                }),
                        ),
                    )
                    .child(
                        div()
                            .pt_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(caption.clone()),
                            )
                            .child({
                                let (file, store) = (saved.clone(), save_store.clone());
                                Button::new("save-picture")
                                    .ghost()
                                    .icon(
                                        Icon::new(IconName::Download)
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .tooltip("Save as…")
                                    .on_click(move |_, window, cx| {
                                        save_as(file.clone(), store.clone(), window, cx)
                                    })
                            }),
                    )
            })
    });
}

/// The whole picture for the viewer. Lives as long as the dialog; closing
/// it drops this, which stops the download and frees the picture.
struct Viewer {
    full: Option<Prepared>,
    _task: Task<()>,
}

impl Viewer {
    /// `cache`, to remember the whole picture's size: given when it's behind
    /// a thumbnail (else the message already says it).
    fn new(
        session: Session,
        url: String,
        cache: Option<Rc<Cache>>,
        cx: &mut Context<Self>,
    ) -> Self {
        log::debug!("viewer: downloading the whole picture, {url}");
        let remember_as = url.clone();
        let task = cx.spawn(async move |this, cx| {
            let download = tokio_bridge::run(async move { session.download(&url).await }).await;
            let prepared = match download {
                Ok(download) => {
                    cx.background_spawn(async move { prepare(download.bytes, KEPT_FULL) })
                        .await
                }
                Err(error) => {
                    log::warn!("couldn't download a picture to view: {error}");
                    None
                }
            };
            if let Some(prepared) = &prepared {
                log::debug!(
                    "viewer: the whole picture, {}×{}",
                    prepared.width,
                    prepared.height
                );
                if let Some(cache) = &cache {
                    cache.save_original_size(&remember_as, (prepared.width, prepared.height));
                }
            }
            _ = this.update(cx, |this, cx| {
                this.full = prepared;
                cx.notify();
            });
        });
        Self {
            full: None,
            _task: task,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{first_file, fit, human_size, safe_name, suggested_name};
    use rocketchat_api::message::Message;
    use serde_json::json;

    fn with_attachments(attachments: serde_json::Value) -> Message {
        serde_json::from_value(json!({
            "_id": "m", "rid": "r", "msg": "", "ts": "2026-12-11T10:00:00Z",
            "u": { "_id": "ann", "username": "ann" },
            "attachments": attachments,
        }))
        .unwrap()
    }

    #[test]
    fn suggested_names_keep_what_a_file_name_can_hold() {
        assert_eq!(
            suggested_name("Clipboard - December 10th, 2026 7:23 AM.png"),
            "Clipboard - December 10th, 2026 7:23 AM.png"
        );
        assert_eq!(suggested_name("logo@300dpi.png"), "logo@300dpi.png");
        assert_eq!(suggested_name("../a/b.png"), "_a_b.png");
        assert_eq!(suggested_name("..."), "file");
    }

    #[test]
    fn saving_takes_the_whole_picture_and_skips_quotes() {
        let picture = with_attachments(json!([
            { "author_name": "bob", "text": "quoted", "message_link": "https://chat/x?msg=1" },
            {
                "title": "photo.png",
                "title_link": "/file-upload/a/photo.png",
                "image_url": "/file-upload/t/photo.png",
            },
        ]));
        let file = first_file(&picture).unwrap();
        assert_eq!(
            file.url, "/file-upload/a/photo.png",
            "the original, not the thumbnail"
        );
        assert_eq!(file.title.as_deref(), Some("photo.png"));

        let report = with_attachments(json!([
            { "title": "report.pdf", "title_link": "/file-upload/c/report.pdf", "format": "PDF" },
        ]));
        assert_eq!(
            first_file(&report).unwrap().url,
            "/file-upload/c/report.pdf"
        );

        let only_a_quote = with_attachments(json!([
            { "author_name": "bob", "text": "quoted", "message_link": "https://chat/x?msg=1" },
        ]));
        assert!(first_file(&only_a_quote).is_none());
    }

    #[test]
    fn fits_without_growing() {
        assert_eq!(fit(640, 400, 320., 320.), (320., 200.));
        let (width, height) = fit(184, 360, 320., 320.);
        assert_eq!(height, 320.);
        assert!((width - 163.6).abs() < 0.1);
        assert_eq!(fit(100, 50, 320., 320.), (100., 50.));
    }

    #[test]
    fn names_and_sizes() {
        assert_eq!(safe_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_name("Q3 report.xlsx"), "Q3 report.xlsx");
        assert_eq!(safe_name(""), "file");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(563_424), "563 KB");
        assert_eq!(human_size(1_260_000), "1.3 MB");
    }
}
