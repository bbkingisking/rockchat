//! The My account window: your account as the server has it, and what the
//! server lets you change about it. Its own window, not a settings page: the
//! settings are this machine's (settings.yaml), while all of this lives on
//! the server, changes by request, and only exists while logged in.
//!
//! Opened from the menu on your own row in the sidebar (and from a line in
//! the settings window); closed on logout. One window at most: asking again
//! brings it to the front. Pages like the settings window's (Profile,
//! Password), and a footer under every page with its buttons and what the
//! last save said. A change the server wants confirmed (a new email or
//! password) asks for the code or password in a dialog.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;

use rocketchat_api::auth::{TwoFactorCode, TwoFactorMethod};
use rocketchat_api::avatar::AvatarOf;
use rocketchat_api::error::ApiErrorKind;
use rocketchat_api::server::AccountOptions;
use rocketchat_api::user::{Profile, ProfileChanges};
use rocketchat_api::{Error, Session};

use crate::tokio_bridge;
use crate::workspace::Workspace;

/// The open window, if there is one.
struct Open(AnyWindowHandle);

impl Global for Open {}

/// Opens the window for `session`'s account, or brings it to the front.
/// `workspace` hears of changes to your name and username.
pub fn open(session: Session, workspace: WeakEntity<Workspace>, cx: &mut App) {
    if let Some(Open(handle)) = cx.try_global::<Open>()
        && cx
            .update_window(*handle, |_, window, _| window.activate_window())
            .is_ok()
    {
        log::debug!("account window: already open, bringing it to the front");
        return;
    }
    log::debug!("account window: opening");
    let size = size(px(760.), px(560.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("My account".into()),
            ..Default::default()
        }),
        window_min_size: Some(gpui_kit::size(px(560.), px(360.))),
        // As the settings window: floating on Linux, so tiling compositors
        // don't tile it; a normal window on macOS.
        kind: if cfg!(target_os = "macos") {
            WindowKind::Normal
        } else {
            WindowKind::Floating
        },
        ..Default::default()
    };
    let opening = open_window(options, cx, move |window, cx| {
        cx.new(|cx| AccountWindow::new(session, workspace, window, cx))
    });
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, _)) => cx.update(|cx| cx.set_global(Open(handle))),
        Err(error) => log::warn!("couldn't open the account window: {error}"),
    })
    .detach();
}

/// Closes the window, if open: on logout, its session is gone.
pub fn close(cx: &mut App) {
    if let Some(Open(handle)) = cx.try_global::<Open>().map(|open| Open(open.0)) {
        log::debug!("account window: closing");
        _ = cx.update_window(handle, |_, window, _| window.remove_window());
        cx.remove_global::<Open>();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Profile,
    Password,
}

impl Page {
    const ALL: [Page; 2] = [Page::Profile, Page::Password];

    fn name(self) -> &'static str {
        match self {
            Page::Profile => "Profile",
            Page::Password => "Password",
        }
    }
}

/// The profile's text fields, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Username,
    Email,
    Bio,
    Nickname,
}

impl Field {
    const ALL: [Field; 5] = [
        Field::Name,
        Field::Username,
        Field::Email,
        Field::Bio,
        Field::Nickname,
    ];

    fn title(self) -> &'static str {
        match self {
            Field::Name => "Name",
            Field::Username => "Username",
            Field::Email => "Email",
            Field::Bio => "Bio",
            Field::Nickname => "Nickname",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Field::Name => "What people see you as.",
            Field::Username => "Your @handle, for mentions and links to you.",
            Field::Email => "For notifications, password resets and email codes.",
            Field::Bio => "A few words about you, on your profile.",
            Field::Nickname => "Another name you go by, on your profile.",
        }
    }

    fn allowed(self, options: &AccountOptions) -> bool {
        match self {
            Field::Name => options.change_name,
            Field::Username => options.change_username,
            Field::Email => options.change_email,
            Field::Bio | Field::Nickname => options.change_profile,
        }
    }

    /// Its value in `profile`, empty if unset.
    fn of(self, profile: &Profile) -> String {
        match self {
            Field::Name => profile.name.clone(),
            Field::Username => Some(profile.username.clone()),
            Field::Email => profile.email.as_ref().map(|email| email.address.clone()),
            Field::Bio => profile.bio.clone(),
            Field::Nickname => profile.nickname.clone(),
        }
        .unwrap_or_default()
    }

    /// Puts `value` in `changes`.
    fn set(self, changes: &mut ProfileChanges, value: String) {
        let field = match self {
            Field::Name => &mut changes.name,
            Field::Username => &mut changes.username,
            Field::Email => &mut changes.email,
            Field::Bio => &mut changes.bio,
            Field::Nickname => &mut changes.nickname,
        };
        *field = Some(value);
    }
}

/// What the page knows of the account.
enum Loaded {
    Loading,
    Failed(String),
    Ready {
        profile: Profile,
        options: AccountOptions,
    },
}

/// Changes waiting for the second check the server asked for.
struct Pending {
    changes: ProfileChanges,
    method: TwoFactorMethod,
    /// The last code given was wrong.
    wrong: bool,
}

/// A change to your picture: it takes effect at once, not with Save.
enum PictureChange {
    Upload {
        name: String,
        content_type: String,
        bytes: Vec<u8>,
    },
    Link(String),
    Reset,
}

/// Pixels to fetch your picture at: twice the 64 it's shown, for sharp
/// pictures on high-density screens.
const PICTURE_SIZE: u32 = 128;

/// How often, and how long at most, to look for a new picture: the server
/// stores it a moment after saying yes.
const PICTURE_POLL: std::time::Duration = std::time::Duration::from_millis(300);
const PICTURE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The last thing a save said, in the footer.
enum Outcome {
    Saved(&'static str),
    Failed(String),
}

pub struct AccountWindow {
    session: Session,
    workspace: WeakEntity<Workspace>,
    page: Page,
    loaded: Loaded,
    /// One input per [`Field`], in order.
    fields: Vec<Entity<InputState>>,
    new_password: Entity<InputState>,
    new_password_again: Entity<InputState>,
    /// The second check's code or password.
    check: Entity<InputState>,
    /// The address in the From a link… dialog.
    picture_link: Entity<InputState>,
    /// Your picture as the server has it, once fetched; `None` meanwhile or
    /// if it couldn't be.
    picture: Option<Arc<Image>>,
    _picture_fetch: Option<Task<()>>,
    pending: Option<Pending>,
    outcome: Option<Outcome>,
    busy: bool,
    focus: FocusHandle,
    /// The request in flight. Kept because dropping a `Task` cancels it.
    _request: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl AccountWindow {
    fn new(
        session: Session,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fields: Vec<_> = Field::ALL
            .iter()
            .map(|_| cx.new(|cx| InputState::new(window, cx)))
            .collect();
        let new_password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let new_password_again = cx.new(|cx| InputState::new(window, cx).masked(true));
        let check = cx.new(|cx| InputState::new(window, cx));
        let picture_link =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/me.png"));
        // Typing changes what Save can do; Enter does what the nearest
        // button does.
        let mut _subscriptions = Vec::new();
        for input in &fields {
            _subscriptions.push(
                cx.subscribe_in(input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.save_profile(window, cx),
                    _ => {}
                }),
            );
        }
        for input in [&new_password, &new_password_again] {
            _subscriptions.push(
                cx.subscribe_in(input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.change_password(window, cx),
                    _ => {}
                }),
            );
        }
        _subscriptions.push(
            cx.subscribe_in(&check, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.confirm(window, cx);
                }
            }),
        );
        _subscriptions.push(cx.subscribe_in(
            &picture_link,
            window,
            |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.use_picture_link(window, cx);
                }
            },
        ));
        let mut this = Self {
            session,
            workspace,
            page: Page::Profile,
            loaded: Loaded::Loading,
            fields,
            new_password,
            new_password_again,
            check,
            picture_link,
            picture: None,
            _picture_fetch: None,
            pending: None,
            outcome: None,
            busy: false,
            focus: cx.focus_handle(),
            _request: None,
            _subscriptions,
        };
        this.load(window, cx);
        this.fetch_picture(cx);
        window.focus(&this.focus, cx);
        this
    }

    /// Asks the server for the account and what may change about it.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loaded = Loaded::Loading;
        let session = self.session.clone();
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = tokio_bridge::run(async move {
                let profile = session.profile().await?;
                let options = session.client().account_options().await?;
                Ok::<_, Error>((profile, options))
            })
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((profile, options)) => {
                        log::debug!("account window: loaded; may change {options:?}");
                        this.show(profile, options, window, cx);
                    }
                    Err(error) => {
                        log::warn!("account window: couldn't load the account: {error}");
                        this.loaded = Loaded::Failed(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// `profile` in the fields, as the starting point for changes.
    fn show(
        &mut self,
        profile: Profile,
        options: AccountOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (field, input) in Field::ALL.iter().zip(&self.fields) {
            let value = field.of(&profile);
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        self.loaded = Loaded::Ready { profile, options };
    }

    /// Fetches your picture, bigger than the sidebar's.
    fn fetch_picture(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        self._picture_fetch = Some(cx.spawn(async move |this, cx| {
            let result = tokio_bridge::run(async move {
                let me = session.me().await?;
                session
                    .avatar(AvatarOf::User(&me.username), PICTURE_SIZE)
                    .await
            })
            .await;
            _ = this.update(cx, |this, cx| {
                match result {
                    Ok(avatar) => {
                        let format = avatar
                            .content_type
                            .as_deref()
                            .and_then(|kind| kind.split(';').next())
                            .and_then(|kind| ImageFormat::from_mime_type(kind.trim()))
                            .unwrap_or(ImageFormat::Png);
                        this.picture = Some(Arc::new(Image::from_bytes(format, avatar.bytes)));
                    }
                    Err(error) => log::debug!("account window: no picture: {error}"),
                }
                cx.notify();
            });
        }));
    }

    /// The system's file picker, for a new picture.
    fn pick_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let name = path.file_name().map_or_else(
                || "picture".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            let content_type = image_type(&name);
            let read = cx
                .background_spawn(async move { std::fs::read(&path) })
                .await;
            _ = this.update_in(cx, |this, window, cx| match read {
                Ok(bytes) => {
                    let change = PictureChange::Upload {
                        name,
                        content_type: content_type.to_owned(),
                        bytes,
                    };
                    this.change_picture(change, window, cx);
                }
                Err(error) => {
                    this.outcome = Some(Outcome::Failed(format!("Couldn't read {name}: {error}.")));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A dialog asking for the picture's address on the web.
    fn ask_picture_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let link = self.picture_link.clone();
        link.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        window.open_dialog(cx, move |dialog, _, cx| {
            let use_it = this.clone();
            let theme = cx.theme();
            dialog
                .font(crate::fonts::ui(cx))
                .w(px(420.))
                .title("Picture from a link")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_sm().text_color(theme.muted_foreground).child(
                            "The address of an image on the web. The server fetches it; \
                             it won't from a private network.",
                        ))
                        .child(Input::new(&link)),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-link")
                                .ghost()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("use-link").primary().label("Use it").on_click(
                            move |_, window, cx| {
                                _ = use_it
                                    .update(cx, |account, cx| account.use_picture_link(window, cx));
                            },
                        )),
                )
        });
    }

    /// The From a link… dialog's address, if there is one: the dialog
    /// closes and the server is asked to use it. (Its Use it button, and
    /// Enter in its field.)
    fn use_picture_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.picture_link.read(cx).value().trim().to_owned();
        if url.is_empty() {
            return;
        }
        window.close_dialog(cx);
        self.change_picture(PictureChange::Link(url), window, cx);
    }

    /// Sends a change to your picture; then fetches it afresh, here and in
    /// the main window.
    fn change_picture(
        &mut self,
        change: PictureChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let (what, done) = match &change {
            PictureChange::Upload { name, .. } => (format!("upload {name}"), "Picture changed."),
            PictureChange::Link(_) => ("a link".to_owned(), "Picture changed."),
            PictureChange::Reset => ("reset".to_owned(), "Picture reset to the default."),
        };
        log::debug!("account window: picture: {what}");
        let before = match &self.loaded {
            Loaded::Ready { profile, .. } => profile.avatar_etag.clone(),
            _ => None,
        };
        self.busy = true;
        self.outcome = None;
        cx.notify();
        let session = self.session.clone();
        let was = before.clone();
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = tokio_bridge::run(async move {
                let before = was;
                match change {
                    PictureChange::Upload {
                        name,
                        content_type,
                        bytes,
                    } => session.set_avatar(&name, &content_type, bytes).await?,
                    PictureChange::Link(url) => session.set_avatar_url(&url).await?,
                    PictureChange::Reset => session.reset_avatar().await?,
                }
                // The server says yes before your account points at the new
                // picture: it stores the image, then updates the account on a
                // 500 ms timer nobody waits for (setUserAvatar, 8.9: "TODO:
                // Why was this timeout added?"). So wait for the picture's tag
                // to change, so the new one is what's fetched.
                let mut waited = std::time::Duration::ZERO;
                loop {
                    let after = session.profile().await?.avatar_etag;
                    if after != before || waited >= PICTURE_WAIT {
                        return Ok::<_, Error>((after, waited));
                    }
                    tokio::time::sleep(PICTURE_POLL).await;
                    waited += PICTURE_POLL;
                }
            })
            .await;
            _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match result {
                    Ok((after, waited)) if after == before => {
                        log::debug!(
                            "account window: picture: still {before:?} after {waited:?}; \
                             the server said yes but hasn't shown it"
                        );
                        this.outcome = Some(Outcome::Failed(
                            "The server took it but hasn't shown it yet; look again in a moment."
                                .into(),
                        ));
                        this.fetch_picture(cx);
                    }
                    Ok((after, waited)) => {
                        log::debug!(
                            "account window: picture changed ({before:?} → {after:?}, \
                             stored after {waited:?})"
                        );
                        if let Loaded::Ready { profile, .. } = &mut this.loaded {
                            profile.avatar_etag = after;
                        }
                        this.outcome = Some(Outcome::Saved(done));
                        this.fetch_picture(cx);
                        _ = this
                            .workspace
                            .update(cx, |workspace, cx| workspace.avatar_changed(cx));
                    }
                    Err(error) => {
                        log::debug!("account window: picture not changed: {error}");
                        this.outcome = Some(Outcome::Failed(describe_picture_error(&error)));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// The fields that differ from the account, as changes; trimmed, as
    /// the web client does.
    fn profile_changes(&self, cx: &App) -> ProfileChanges {
        let mut changes = ProfileChanges::default();
        let Loaded::Ready { profile, options } = &self.loaded else {
            return changes;
        };
        for (field, input) in Field::ALL.iter().zip(&self.fields) {
            let value = input.read(cx).value().trim().to_owned();
            if field.allowed(options) && value != field.of(profile) {
                field.set(&mut changes, value);
            }
        }
        changes
    }

    /// Back to what the account has.
    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Loaded::Ready { profile, options } = &self.loaded {
            let (profile, options) = (profile.clone(), *options);
            self.show(profile, options, window, cx);
        }
        self.outcome = None;
        cx.notify();
    }

    fn save_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changes = self.profile_changes(cx);
        if changes.is_empty() || self.busy {
            return;
        }
        if changes.username.as_deref() == Some("") {
            self.outcome = Some(Outcome::Failed("A username can't be empty.".into()));
            return cx.notify();
        }
        self.send(changes, None, window, cx);
    }

    fn change_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let password = self.new_password.read(cx).value().to_string();
        let again = self.new_password_again.read(cx).value().to_string();
        if password.is_empty() {
            return;
        }
        if password != again {
            self.outcome = Some(Outcome::Failed("The two passwords differ.".into()));
            return cx.notify();
        }
        let changes = ProfileChanges {
            new_password: Some(password),
            ..Default::default()
        };
        self.send(changes, None, window, cx);
    }

    /// The waiting changes again, with the code or password typed in.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.pending else {
            return;
        };
        let typed = self.check.read(cx).value().to_string();
        if typed.trim().is_empty() || self.busy {
            return;
        }
        let code = match pending.method {
            TwoFactorMethod::Password => TwoFactorCode::password(&typed),
            method => TwoFactorCode::new(method, typed),
        };
        self.send(pending.changes.clone(), Some(code), window, cx);
    }

    /// The dialog was closed without confirming: the changes stay typed in,
    /// not saved.
    fn cancel_check(&mut self, cx: &mut Context<Self>) {
        if self.pending.take().is_some() {
            log::debug!("account window: second check given up");
            self.outcome = Some(Outcome::Failed("Not saved: not confirmed.".into()));
            cx.notify();
        }
    }

    /// The dialog asking for the second check, over the window. Built again
    /// on every frame it shows, from what's pending then.
    fn open_check_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let check = self.check.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let Some(account) = this.upgrade() else {
                return dialog;
            };
            let account = account.read(cx);
            let Some(pending) = &account.pending else {
                return dialog;
            };
            let theme = cx.theme();
            let email = match &account.loaded {
                Loaded::Ready { profile, .. } => profile.email.as_ref().map(|e| e.address.clone()),
                _ => None,
            };
            let (title, ask) = match pending.method {
                TwoFactorMethod::Totp => (
                    "Enter your 2FA code",
                    "The code from your authenticator app confirms this change.".to_owned(),
                ),
                TwoFactorMethod::Email => (
                    "Enter the emailed code",
                    match email {
                        Some(email) => {
                            format!("A code is on its way to {email}; it confirms this change.")
                        }
                        None => {
                            "A code is on its way to your email; it confirms this change.".into()
                        }
                    },
                ),
                _ => (
                    "Enter your password",
                    "Your current password confirms this change.".to_owned(),
                ),
            };
            let wrong = match pending.method {
                TwoFactorMethod::Password => "That isn't your password.",
                _ => "That code didn't work.",
            };
            let (cancel, confirm) = (this.clone(), this.clone());
            dialog
                .font(crate::fonts::ui(cx))
                .w(px(380.))
                .title(title)
                .on_close({
                    let this = this.clone();
                    move |_, _, cx| {
                        _ = this.update(cx, |account, cx| account.cancel_check(cx));
                    }
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(ask),
                        )
                        .child(Input::new(&check))
                        .when(pending.wrong, |body| {
                            body.child(div().text_sm().text_color(theme.danger).child(wrong))
                        }),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-check")
                                .ghost()
                                .label("Cancel")
                                .on_click(move |_, window, cx| {
                                    _ = cancel.update(cx, |account, cx| account.cancel_check(cx));
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("confirm")
                                .primary()
                                .label("Confirm")
                                .loading(account.busy)
                                .on_click(move |_, window, cx| {
                                    _ = confirm
                                        .update(cx, |account, cx| account.confirm(window, cx));
                                }),
                        ),
                )
        });
    }

    /// Sends `changes`; on success shows the account as the server now has
    /// it; if the server wants a second check, asks for it.
    fn send(
        &mut self,
        changes: ProfileChanges,
        check: Option<TwoFactorCode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let password = changes.new_password.is_some();
        log::debug!(
            "account window: saving {}{}",
            describe_changes(&changes),
            if check.is_some() {
                ", with a second check"
            } else {
                ""
            }
        );
        self.busy = true;
        self.outcome = None;
        let session = self.session.clone();
        cx.notify();
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let sent = changes.clone();
            let result = tokio_bridge::run(async move {
                session.update_profile(&sent, check.as_ref()).await
            })
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(profile) => {
                        log::debug!("account window: saved");
                        if this.pending.take().is_some() {
                            window.close_dialog(cx);
                        }
                        this.tell_workspace(&profile, cx);
                        if password {
                            for input in [&this.new_password, &this.new_password_again] {
                                input.update(cx, |input, cx| input.set_value("", window, cx));
                            }
                        }
                        let options = match &this.loaded {
                            Loaded::Ready { options, .. } => *options,
                            _ => AccountOptions::from_settings(&[]),
                        };
                        this.show(profile, options, window, cx);
                        this.outcome = Some(Outcome::Saved(if password {
                            "Password changed. Your other sessions are logged out."
                        } else {
                            "Saved."
                        }));
                    }
                    Err(Error::Api(api))
                        if matches!(
                            api.kind(),
                            ApiErrorKind::TwoFactorRequired(_) | ApiErrorKind::TwoFactorInvalid(_)
                        ) =>
                    {
                        let (challenge, wrong) = match api.kind() {
                            ApiErrorKind::TwoFactorRequired(challenge) => (challenge, false),
                            ApiErrorKind::TwoFactorInvalid(challenge) => (challenge, true),
                            _ => unreachable!(),
                        };
                        log::debug!(
                            "account window: the server wants a second check ({:?}); wrong: {wrong}",
                            challenge.method
                        );
                        if challenge.method == TwoFactorMethod::Unknown {
                            this.outcome = Some(Outcome::Failed(
                                "The server wants a kind of check rockchat doesn't know; \
                                 change this on the server's web page."
                                    .into(),
                            ));
                        } else {
                            let asking = this.pending.is_some();
                            this.pending = Some(Pending {
                                changes,
                                method: challenge.method,
                                wrong,
                            });
                            if !asking {
                                this.open_check_dialog(window, cx);
                            }
                            this.check.update(cx, |input, cx| {
                                input.set_masked(
                                    challenge.method == TwoFactorMethod::Password,
                                    window,
                                    cx,
                                );
                                input.set_value("", window, cx);
                                input.focus(window, cx);
                            });
                        }
                    }
                    Err(error) => {
                        log::debug!("account window: not saved: {error}");
                        if this.pending.take().is_some() {
                            window.close_dialog(cx);
                        }
                        this.outcome = Some(Outcome::Failed(describe_error(&error)));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Your name and username in the sidebar's row, as changed.
    fn tell_workspace(&self, profile: &Profile, cx: &mut App) {
        _ = self.workspace.update(cx, |workspace, cx| {
            workspace.profile_changed(profile, cx);
        });
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let pages = Page::ALL.into_iter().map(|page| {
            let selected = page == self.page;
            div()
                .id(page.name())
                .px_2()
                .py_1()
                .rounded(crate::workspace::ITEM_RADIUS)
                .text_sm()
                .cursor_pointer()
                .when(selected, |item| {
                    item.bg(theme.sidebar_accent)
                        .text_color(theme.sidebar_accent_foreground)
                })
                .when(!selected, |item| {
                    item.text_color(theme.sidebar_foreground)
                        .hover(|item| item.bg(theme.sidebar_accent.opacity(0.5)))
                })
                .child(page.name())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.page != page {
                        log::debug!("account window: page {}", page.name());
                        this.page = page;
                        this.outcome = None;
                    }
                    cx.notify();
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(200.))
            .h_full()
            .flex_none()
            .p_3()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                div()
                    .px_2()
                    .pb_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(crate::login::host(self.session.client().server()).to_owned()),
            )
            .children(pages)
    }

    /// A row like the settings window's: the title and a line under it on
    /// the left, the control on the right.
    fn row(
        &self,
        title: &'static str,
        description: String,
        control: impl IntoElement,
        cx: &App,
    ) -> Div {
        let theme = cx.theme();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_6()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_medium().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(description),
                    ),
            )
            .child(div().flex_none().w(px(280.)).child(control))
    }

    /// While loading, or if it failed: instead of any page.
    fn not_ready(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        match &self.loaded {
            Loaded::Loading => Some(
                div()
                    .pt_8()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Loading your account…")
                    .into_any_element(),
            ),
            Loaded::Failed(why) => Some(
                div()
                    .pt_8()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.danger)
                            .child(format!("Couldn't load your account: {why}")),
                    )
                    .child(
                        Button::new("retry")
                            .outline()
                            .small()
                            .label("Try again")
                            .on_click(cx.listener(|this, _, window, cx| this.load(window, cx))),
                    )
                    .into_any_element(),
            ),
            Loaded::Ready { .. } => None,
        }
    }

    fn heading(text: &'static str) -> Div {
        div().pt_4().pb_1().text_lg().font_semibold().child(text)
    }

    /// Your picture, with what can be done to it.
    fn picture_row(
        &self,
        profile: &Profile,
        options: &AccountOptions,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let size = px(64.);
        let picture = match &self.picture {
            Some(image) => img(image.clone())
                .size(size)
                .rounded_full()
                .into_any_element(),
            None => div()
                .size(size)
                .rounded_full()
                .bg(theme.muted)
                .into_any_element(),
        };
        let allowed = options.change_avatar;
        let description = if allowed {
            "Shown next to your name and messages."
        } else {
            "Your server doesn't let you change this."
        };
        div()
            .flex()
            .items_center()
            .gap_4()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(div().flex_none().child(picture))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_medium().child("Picture"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(description),
                    ),
            )
            .when(allowed, |row| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap_2()
                        .child(
                            Button::new("upload-picture")
                                .outline()
                                .small()
                                .label("Upload…")
                                .disabled(self.busy)
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.pick_picture(window, cx)
                                    }),
                                ),
                        )
                        .child(
                            Button::new("link-picture")
                                .outline()
                                .small()
                                .label("From a link…")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.ask_picture_link(window, cx)
                                })),
                        )
                        .when(profile.avatar_etag.is_some(), |buttons| {
                            buttons.child(
                                Button::new("reset-picture")
                                    .ghost()
                                    .small()
                                    .label("Reset")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.change_picture(PictureChange::Reset, window, cx)
                                    })),
                            )
                        }),
                )
            })
    }

    fn profile_page(
        &self,
        profile: &Profile,
        options: &AccountOptions,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut page = div()
            .flex()
            .flex_col()
            .child(Self::heading("Profile"))
            .child(self.picture_row(profile, options, cx));
        for (field, input) in Field::ALL.iter().zip(&self.fields) {
            let allowed = field.allowed(options);
            let mut description = field.description().to_owned();
            if *field == Field::Email
                && let Some(email) = &profile.email
                && !email.verified
            {
                description.push_str(" Not confirmed yet.");
            }
            if !allowed {
                description = "Your server doesn't let you change this.".into();
            }
            page = page.child(self.row(
                field.title(),
                description,
                Input::new(input).small().disabled(!allowed || self.busy),
                cx,
            ));
        }
        page
    }

    fn password_page(&self, profile: &Profile, options: &AccountOptions, cx: &App) -> Div {
        let page = div().flex().flex_col().child(Self::heading("Password"));
        let why_not = if !profile.has_password {
            Some("Your account has no password: you log in another way, such as single sign-on.")
        } else if !options.change_password {
            Some("Your server doesn't let you change your password here.")
        } else {
            None
        };
        if let Some(why) = why_not {
            return page.child(
                div()
                    .pt_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(why),
            );
        }
        page.child(self.row(
            "New password",
            "Changing it logs you out everywhere else.".into(),
            Input::new(&self.new_password).small().disabled(self.busy),
            cx,
        ))
        .child(
            self.row(
                "New password again",
                "To be sure it's what you meant.".into(),
                Input::new(&self.new_password_again)
                    .small()
                    .disabled(self.busy),
                cx,
            ),
        )
    }

    /// Under every page: what the last save said on the left, the page's
    /// buttons on the right.
    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let message = self.outcome.as_ref().map(|outcome| {
            let (text, color): (SharedString, _) = match outcome {
                Outcome::Saved(text) => ((*text).into(), theme.muted_foreground),
                Outcome::Failed(text) => (text.clone().into(), theme.danger),
            };
            div().text_sm().text_color(color).child(text)
        });
        let ready = matches!(self.loaded, Loaded::Ready { .. });
        let buttons = match self.page {
            Page::Profile => {
                let changed = !self.profile_changes(cx).is_empty();
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("revert")
                            .ghost()
                            .small()
                            .label("Revert")
                            .disabled(!changed || self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.revert(window, cx))),
                    )
                    .child(
                        Button::new("save")
                            .primary()
                            .small()
                            .label("Save changes")
                            .loading(self.busy && self.pending.is_none())
                            .disabled(!changed || self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_profile(window, cx)),
                            ),
                    )
            }
            Page::Password => {
                let possible = match &self.loaded {
                    Loaded::Ready { profile, options } => {
                        profile.has_password && options.change_password
                    }
                    _ => false,
                };
                let typed = !self.new_password.read(cx).value().is_empty();
                div().flex().gap_2().when(possible, |buttons| {
                    buttons.child(
                        Button::new("change-password")
                            .primary()
                            .small()
                            .label("Change password")
                            .loading(self.busy && self.pending.is_none())
                            .disabled(!typed || self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.change_password(window, cx)),
                            ),
                    )
                })
            }
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .min_h(px(52.))
            .px_8()
            .py_2()
            .border_t_1()
            .border_color(theme.border)
            .child(div().flex_1().min_w_0().children(message))
            .when(ready, |footer| footer.child(buttons))
    }
}

/// Which fields `changes` has, for the log: never their values.
fn describe_changes(changes: &ProfileChanges) -> String {
    let fields = [
        ("name", changes.name.is_some()),
        ("username", changes.username.is_some()),
        ("email", changes.email.is_some()),
        ("bio", changes.bio.is_some()),
        ("nickname", changes.nickname.is_some()),
        ("password", changes.new_password.is_some()),
    ];
    fields
        .iter()
        .filter(|(_, set)| *set)
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A picture file's type, from its name; the server checks the contents.
fn image_type(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("bmp") => "image/bmp",
        _ => "application/octet-stream",
    }
}

/// A picture change's error, in words.
fn describe_picture_error(error: &Error) -> String {
    match error {
        Error::Api(api) => match api.code() {
            "error-avatar-invalid-url" => {
                "The server couldn't use that link: it must be an image it can reach.".into()
            }
            "ufs: cannot upload file" => "That file isn't an image the server can use.".into(),
            "error-not-allowed" => "Your server doesn't let you change your picture.".into(),
            _ => format!("Not changed: {error}"),
        },
        _ => format!("Not changed: {error}"),
    }
}

/// A save's error, in words.
fn describe_error(error: &Error) -> String {
    match error {
        Error::Api(api) => match api.code() {
            "error-could-not-save-identity" | "error-field-unavailable" => {
                "That username is taken, or not allowed.".into()
            }
            "error-invalid-email" | "Email already exists" => {
                "That email address can't be used: it may belong to another account.".into()
            }
            _ => format!("Not saved: {error}"),
        },
        _ => format!("Not saved: {error}"),
    }
}

impl Render for AccountWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.not_ready(cx) {
            Some(element) => element,
            None => {
                let Loaded::Ready { profile, options } = &self.loaded else {
                    unreachable!()
                };
                match self.page {
                    Page::Profile => self.profile_page(profile, options, cx),
                    Page::Password => self.password_page(profile, options, cx),
                }
                .into_any_element()
            }
        };
        let page = div()
            .id("account-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_8()
            .pb_6()
            .child(body);
        div()
            .track_focus(&self.focus)
            // Escape closes it, as the settings window does; but while a
            // dialog is up, Escape is the dialog's.
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.key == "escape" && !key.modifiers.modified() && !window.has_active_dialog(cx)
                {
                    log::debug!("account window: Escape closes it");
                    window.remove_window();
                }
            }))
            .size_full()
            .font(crate::fonts::ui(cx))
            .flex()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(page)
                    .child(self.footer(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use rocketchat_api::user::ProfileChanges;

    #[test]
    fn logs_name_fields_not_values() {
        let changes = ProfileChanges {
            name: Some("Secret Name".into()),
            new_password: Some("hunter2".into()),
            ..Default::default()
        };
        let logged = super::describe_changes(&changes);
        assert_eq!(logged, "name, password");
    }
}
