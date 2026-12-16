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
//!
//! It opens with your account as last seen (from the cache), while the
//! server is asked for it afresh. You can type meanwhile; changing anything
//! waits for the fresh one.

use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::dialog::{Dialog, DialogId};
use rocketchat_api::auth::{AppTwoFactorSetup, TwoFactorCode, TwoFactorMethod};
use rocketchat_api::avatar::AvatarOf;
use rocketchat_api::error::ApiErrorKind;
use rocketchat_api::server::AccountOptions;
use rocketchat_api::user::AccessToken;
use rocketchat_api::user::{Profile, ProfileChanges};
use rocketchat_api::{Error, Session};

use crate::cache::Cache;
use crate::tokio_bridge;
use crate::workspace::Workspace;

/// The open window, if there is one.
struct Open(AnyWindowHandle);

impl Global for Open {}

/// The data exports asked for while logged in (HTML, then JSON), for whose
/// account: so a window opened later picks them up again. The server can't
/// be asked about one without making it; asking about one it has is safe.
struct AskedExports(String, [bool; 2]);

impl Global for AskedExports {}

/// Opens the window for `session`'s account, or brings it to the front.
/// `workspace` hears of changes to your name and username.
/// `required`: opened because your server requires 2FA and you have none
/// on; it starts at Security, which says so (as it always does when it's
/// required).
pub fn open(
    session: Session,
    cache: Rc<Cache>,
    workspace: WeakEntity<Workspace>,
    required: bool,
    cx: &mut App,
) {
    if let Some(Open(handle)) = cx.try_global::<Open>()
        && cx
            .update_window(*handle, |_, window, _| window.activate_window())
            .is_ok()
    {
        log::debug!("account window: already open, bringing it to the front");
        return;
    }
    log::debug!(
        "account window: opening{}",
        if required {
            ", as your server requires 2FA"
        } else {
            ""
        }
    );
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
        cx.new(|cx| AccountWindow::new(session, cache, workspace, required, window, cx))
    });
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, _)) => cx.update(|cx| cx.set_global(Open(handle))),
        Err(error) => log::warn!("couldn't open the account window: {error}"),
    })
    .detach();
}

/// Closes the window, if open: on logout, its session is gone.
pub fn close(cx: &mut App) {
    if cx.has_global::<AskedExports>() {
        cx.remove_global::<AskedExports>();
    }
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
    Security,
    Tokens,
    Data,
}

impl Page {
    const ALL: [Page; 5] = [
        Page::Profile,
        Page::Password,
        Page::Security,
        Page::Tokens,
        Page::Data,
    ];

    fn name(self) -> &'static str {
        match self {
            Page::Profile => "Profile",
            Page::Password => "Password",
            Page::Security => "Security",
            Page::Tokens => "Access tokens",
            Page::Data => "Your data",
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
// There's one per window: its size doesn't matter.
#[allow(clippy::large_enum_variant)]
enum Loaded {
    Loading,
    Failed(String),
    Ready {
        profile: Profile,
        options: AccountOptions,
        refresh: Refresh,
    },
}

/// Whether the account shown is the server's, or still the stored one.
enum Refresh {
    Waiting,
    /// It couldn't be fetched: what to say about it.
    Failed(String),
    Done,
}

/// What the window asks the server for that may need a second check.
#[derive(Clone)]
enum Action {
    Profile(ProfileChanges),
    /// Starting to set up 2FA with an app.
    StartApp,
    /// Finishing that, with the app's code.
    FinishApp(String),
    StopEmailCodes,
    /// A new access token: its name, and whether it skips 2FA.
    MakeToken(String, bool),
    RegenerateToken(String),
    RemoveToken(String),
}

impl Action {
    /// For the log: never values.
    fn describe(&self) -> String {
        match self {
            Action::Profile(changes) => format!("saving {}", describe_changes(changes)),
            Action::StartApp => "starting 2FA by app".into(),
            Action::FinishApp(_) => "finishing 2FA by app".into(),
            Action::StopEmailCodes => "turning email codes off".into(),
            Action::MakeToken(..) => "making an access token".into(),
            Action::RegenerateToken(_) => "regenerating an access token".into(),
            Action::RemoveToken(_) => "removing an access token".into(),
        }
    }
}

/// What an [`Action`] got back.
enum Done {
    Profile(Profile),
    StartedApp(AppTwoFactorSetup),
    AppOn(Vec<String>),
    StoppedEmailCodes,
    /// A token made or regenerated: its name and the token itself.
    Token(String, String),
    TokenRemoved,
}

/// Your access tokens, as the Tokens page knows them.
enum Tokens {
    Loading,
    /// The server doesn't let you have any (no `create-personal-access-tokens`).
    NotAllowed,
    Failed(String),
    Listed(Vec<AccessToken>),
}

/// An export of your data (HTML or JSON), as far as this window knows: the
/// server can't be asked without making one, so it starts unasked.
#[derive(Clone)]
enum Export {
    NotAsked,
    /// Asked, and being prepared.
    Preparing,
    /// Ready to download from this path; and where it was saved, if it was.
    Ready(String, Option<String>),
    Saving,
    Failed(String),
}

/// Making a token, in its dialog.
struct NewToken {
    ignore_two_factor: bool,
    /// The name typed is already one of yours.
    taken: bool,
}

/// An action waiting for the second check the server asked for.
struct Pending {
    action: Action,
    method: TwoFactorMethod,
    /// The last code given was wrong.
    wrong: bool,
}

/// What the Security page knows besides the profile.
struct Security {
    /// Whether the server has the REST calls for 2FA (8.8 and later).
    supported: bool,
    /// Backup codes left, with 2FA by app on.
    codes_left: Option<u32>,
    /// Whether one of your roles requires 2FA: said on the Security page.
    required: bool,
}

/// Setting up 2FA with an app, in its dialog.
struct AppSetup {
    setup: AppTwoFactorSetup,
    /// The QR code and how big to show it.
    qr: Option<(Arc<Image>, Pixels)>,
    /// The check that started it, sent again to finish it: the server
    /// wants one both times, and a password does twice. (An emailed code
    /// works once; the server then asks for another.)
    check: Option<TwoFactorCode>,
    /// The last code given was wrong.
    wrong: bool,
}

/// What a code from the app (or a backup code) is asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AppCodeFor {
    TurnOff,
    NewCodes,
}

/// The dialog asking for a code from the app.
struct AskAppCode {
    purpose: AppCodeFor,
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
    cache: Rc<Cache>,
    workspace: WeakEntity<Workspace>,
    page: Page,
    loaded: Loaded,
    /// One input per [`Field`], in order.
    fields: Vec<Entity<InputState>>,
    /// What each started with: one that still has it wasn't typed in.
    starting: Vec<String>,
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
    /// The second check's dialog while it's open.
    check_dialog: Option<DialogId>,
    /// `None` until the server has said.
    security: Option<Security>,
    /// The code from the app, in the 2FA dialogs.
    app_code: Entity<InputState>,
    app_setup: Option<AppSetup>,
    ask_app_code: Option<AskAppCode>,
    /// Backup codes to show, once.
    shown_codes: Option<Vec<String>>,
    tokens: Tokens,
    token_name: Entity<InputState>,
    new_token: Option<NewToken>,
    /// A token just made or regenerated, shown once: its name and itself.
    shown_token: Option<(String, String)>,
    /// The HTML export, then the JSON one.
    exports: [Export; 2],
    /// Each asking the server again until its export is ready.
    _exports: [Option<Task<()>>; 2],
    /// The 2FA dialog (setting up, asking for a code, the backup codes)
    /// while one is open.
    security_dialog: Option<DialogId>,
    outcome: Option<Outcome>,
    busy: bool,
    focus: FocusHandle,
    /// The request in flight. Kept because dropping a `Task` cancels it.
    _request: Option<Task<()>>,
    _load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl AccountWindow {
    fn new(
        session: Session,
        cache: Rc<Cache>,
        workspace: WeakEntity<Workspace>,
        required: bool,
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
        let app_code = cx.new(|cx| InputState::new(window, cx));
        let token_name = cx.new(|cx| InputState::new(window, cx));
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
        // The dialogs' fields need no Enter of their own: Enter is the
        // dialog's Confirm, which each handles with `on_ok` (a field's
        // PressEnter would only arrive after the dialog had closed).
        let mut this = Self {
            session,
            cache,
            workspace,
            page: if required {
                Page::Security
            } else {
                Page::Profile
            },
            loaded: Loaded::Loading,
            fields,
            starting: vec![String::new(); Field::ALL.len()],
            new_password,
            new_password_again,
            check,
            picture_link,
            picture: None,
            _picture_fetch: None,
            pending: None,
            check_dialog: None,
            security: None,
            app_code,
            app_setup: None,
            ask_app_code: None,
            shown_codes: None,
            tokens: Tokens::Loading,
            token_name,
            new_token: None,
            shown_token: None,
            exports: [Export::NotAsked, Export::NotAsked],
            _exports: [None, None],
            security_dialog: None,
            outcome: None,
            busy: false,
            focus: cx.focus_handle(),
            _request: None,
            _load: None,
            _subscriptions,
        };
        this.show_stored(window, cx);
        this.load(window, cx);
        // Exports asked for earlier: picked up where the server is.
        let user_id = this.session.credentials().user_id.clone();
        if let Some(AskedExports(user, asked)) = cx.try_global::<AskedExports>()
            && *user == user_id
        {
            let asked = *asked;
            for full in [false, true] {
                if asked[usize::from(full)] {
                    log::debug!(
                        "account window: data export ({}) asked for earlier",
                        export_name(full)
                    );
                    this.request_export(full, cx);
                }
            }
        }
        window.focus(&this.focus, cx);
        this
    }

    /// Your account as last stored, shown until the server answers.
    fn show_stored(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((profile, options)) = self.cache.account() else {
            log::debug!("account window: nothing stored, waiting for the server");
            return;
        };
        log::debug!("account window: showing the stored account until the fresh one");
        if let Some((content_type, bytes)) = self.cache.my_picture(profile.avatar_etag.as_deref()) {
            self.picture = Some(picture(Some(&content_type), bytes));
        }
        self.show(profile, options, Refresh::Waiting, window, cx);
    }

    /// Asks the server for the account and what may change about it; what's
    /// shown already stays meanwhile. The rest (security, tokens) comes in
    /// by itself and is never stored: out of date, it would mislead.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.loaded {
            Loaded::Ready { refresh, .. } => *refresh = Refresh::Waiting,
            loaded => *loaded = Loaded::Loading,
        }
        self.tokens = Tokens::Loading;
        self.reload_tokens(window, cx);
        let session = self.session.clone();
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let asked = session.clone();
            let result = tokio_bridge::run(async move {
                let client = asked.client();
                tokio::try_join!(asked.profile(), client.account_options())
            })
            .await;
            let (profile, options) = match result {
                Ok(account) => account,
                Err(error) => {
                    log::warn!("account window: couldn't load the account: {error}");
                    _ = this.update(cx, |this, cx| {
                        match &mut this.loaded {
                            Loaded::Ready { refresh, .. } => {
                                *refresh = Refresh::Failed(describe_refresh_error(&error));
                            }
                            loaded => *loaded = Loaded::Failed(error.to_string()),
                        }
                        cx.notify();
                    });
                    return;
                }
            };
            log::debug!("account window: loaded; may change {options:?}");
            let (two_factor_app, roles) = (profile.two_factor_app, profile.roles.clone());
            _ = this.update_in(cx, |this, window, cx| {
                this.show_fresh(profile, options, window, cx);
                cx.notify();
            });
            let security =
                tokio_bridge::run(
                    async move { load_security(&session, two_factor_app, &roles).await },
                )
                .await;
            log::debug!(
                "account window: 2FA calls: {}; 2FA required: {}",
                security.supported,
                security.required
            );
            _ = this.update(cx, |this, cx| {
                this.security = Some(security);
                cx.notify();
            });
        }));
    }

    /// `profile` in the fields, as the starting point for changes.
    fn show(
        &mut self,
        profile: Profile,
        options: AccountOptions,
        refresh: Refresh,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (index, field) in Field::ALL.iter().enumerate() {
            self.fill(index, field.of(&profile), window, cx);
        }
        self.loaded = Loaded::Ready {
            profile,
            options,
            refresh,
        };
    }

    /// Puts `value` in a field, as its starting point.
    fn fill(&mut self, index: usize, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.starting[index] = self.fields[index].update(cx, |input, cx| {
            input.set_value(value, window, cx);
            // As the field has it, which may not be quite as given.
            input.value().to_string()
        });
    }

    /// The account fresh from the server: in the fields too, except those
    /// typed in since the stored one was shown, which keep what was typed.
    fn show_fresh(
        &mut self,
        profile: Profile,
        options: AccountOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = match &self.loaded {
            Loaded::Ready { profile, .. } => Some(profile.clone()),
            _ => None,
        };
        if let Some(before) = before {
            for (index, field) in Field::ALL.iter().enumerate() {
                let typed = self.fields[index].read(cx).value().to_string();
                let fresh = field.of(&profile);
                match refreshed(&typed, &self.starting[index], &field.of(&before), &fresh) {
                    Refreshed::Same => {}
                    Refreshed::Replace => {
                        log::debug!("account window: {} changed elsewhere", field.title());
                        self.fill(index, fresh, window, cx);
                    }
                    Refreshed::KeepTyped => {
                        log::debug!("account window: {}: keeping what's typed", field.title());
                        self.starting[index] = fresh;
                    }
                }
            }
            self.loaded = Loaded::Ready {
                profile,
                options,
                refresh: Refresh::Done,
            };
        } else {
            self.show(profile, options, Refresh::Done, window, cx);
        }
        self.store();
        self.refresh_picture(cx);
    }

    /// Keeps the account as it now is for the next time the window opens.
    fn store(&self) {
        if let Loaded::Ready {
            profile,
            options,
            refresh: Refresh::Done,
        } = &self.loaded
        {
            self.cache.save_account(profile, options);
        }
    }

    /// Whether changes must wait: one is being made, or the account shown
    /// isn't fresh from the server.
    fn locked(&self) -> bool {
        let fresh = matches!(
            self.loaded,
            Loaded::Ready {
                refresh: Refresh::Done,
                ..
            }
        );
        self.busy || !fresh
    }

    /// Your picture, now that the account is fresh: the stored one if its
    /// tag is still right, else fetched. The default one has no tag to tell
    /// by, so it's always fetched (it's tiny).
    fn refresh_picture(&mut self, cx: &mut Context<Self>) {
        let Loaded::Ready { profile, .. } = &self.loaded else {
            return;
        };
        if let Some(etag) = profile.avatar_etag.as_deref()
            && let Some((content_type, bytes)) = self.cache.my_picture(Some(etag))
        {
            log::debug!("account window: the stored picture is up to date");
            self.picture = Some(picture(Some(&content_type), bytes));
            return;
        }
        self.fetch_picture(cx);
    }

    /// Fetches your picture, bigger than the one by your messages.
    fn fetch_picture(&mut self, cx: &mut Context<Self>) {
        let Loaded::Ready { profile, .. } = &self.loaded else {
            return;
        };
        let (username, etag) = (profile.username.clone(), profile.avatar_etag.clone());
        let session = self.session.clone();
        self._picture_fetch = Some(cx.spawn(async move |this, cx| {
            let result = tokio_bridge::run(async move {
                session
                    .avatar(AvatarOf::User(&username), PICTURE_SIZE)
                    .await
            })
            .await;
            _ = this.update(cx, |this, cx| {
                match result {
                    Ok(avatar) => {
                        log::debug!(
                            "account window: picture fetched, {} bytes",
                            avatar.bytes.len()
                        );
                        this.cache.save_my_picture(
                            etag.as_deref(),
                            avatar.content_type.as_deref().unwrap_or_default(),
                            &avatar.bytes,
                        );
                        this.picture = Some(picture(avatar.content_type.as_deref(), avatar.bytes));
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
                // Enter: use it (which closes the dialog itself).
                .on_ok({
                    let this = use_it.clone();
                    move |_, window, cx| {
                        _ = this.update(cx, |account, cx| account.use_picture_link(window, cx));
                        false
                    }
                })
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
        if self.locked() {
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
                        this.store();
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
        let Loaded::Ready {
            profile, options, ..
        } = &self.loaded
        else {
            return changes;
        };
        for ((field, input), starting) in Field::ALL.iter().zip(&self.fields).zip(&self.starting) {
            let value = input.read(cx).value();
            if value.as_ref() as &str == starting {
                continue;
            }
            let value = value.trim().to_owned();
            if field.allowed(options) && value != field.of(profile) {
                field.set(&mut changes, value);
            }
        }
        changes
    }

    /// Back to what the account has.
    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Loaded::Ready { profile, .. } = &self.loaded {
            let profile = profile.clone();
            for (index, field) in Field::ALL.iter().enumerate() {
                self.fill(index, field.of(&profile), window, cx);
            }
        }
        self.outcome = None;
        cx.notify();
    }

    fn save_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changes = self.profile_changes(cx);
        if changes.is_empty() || self.locked() {
            return;
        }
        if changes.username.as_deref() == Some("") {
            self.outcome = Some(Outcome::Failed("A username can't be empty.".into()));
            return cx.notify();
        }
        self.run(Action::Profile(changes), None, window, cx);
    }

    fn change_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked() {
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
        self.run(Action::Profile(changes), None, window, cx);
    }

    /// The waiting action again, with the code or password typed in.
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
        self.run(pending.action.clone(), Some(code), window, cx);
    }

    /// The dialog was closed without confirming: changes stay typed in,
    /// not saved.
    fn cancel_check(&mut self, cx: &mut Context<Self>) {
        self.check_dialog = None;
        if let Some(pending) = self.pending.take() {
            log::debug!("account window: second check given up");
            let message = match pending.action {
                Action::Profile(_) => "Not saved: not confirmed.",
                _ => "Not done: not confirmed.",
            };
            self.outcome = Some(Outcome::Failed(message.into()));
            cx.notify();
        }
    }

    /// Closes the second check's dialog, if it's open.
    fn close_check_dialog(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(id) = self.check_dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    /// The dialog asking for the second check, over the window. Built again
    /// on every frame it shows, from what's pending then.
    fn open_check_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let check = self.check.clone();
        let id = window.open_dialog(cx, move |dialog, _, cx| {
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
                // Enter: confirm, and stay open until the server answers.
                .on_ok({
                    let this = this.clone();
                    move |_, window, cx| {
                        _ = this.update(cx, |account, cx| account.confirm(window, cx));
                        false
                    }
                })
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
                                    _ = cancel.update(cx, |account, cx| {
                                        account.close_check_dialog(window, cx);
                                        account.cancel_check(cx);
                                    });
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
        self.check_dialog = Some(id);
    }

    /// Asks the server for `action`; if it wants a second check, asks for
    /// it, then sends the action again with it.
    fn run(
        &mut self,
        action: Action,
        check: Option<TwoFactorCode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        log::debug!(
            "account window: {}{}",
            action.describe(),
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
        let used = check.clone();
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let sent = action.clone();
            let result = tokio_bridge::run(async move {
                let check = check.as_ref();
                match sent {
                    Action::Profile(changes) => session
                        .update_profile(&changes, check)
                        .await
                        .map(Done::Profile),
                    Action::StartApp => session
                        .start_app_two_factor(check)
                        .await
                        .map(Done::StartedApp),
                    Action::FinishApp(code) => session
                        .finish_app_two_factor(&code, check)
                        .await
                        .map(Done::AppOn),
                    Action::StopEmailCodes => session
                        .stop_email_two_factor(check)
                        .await
                        .map(|()| Done::StoppedEmailCodes),
                    Action::MakeToken(name, ignore) => session
                        .make_access_token(&name, ignore, check)
                        .await
                        .map(|token| Done::Token(name, token)),
                    Action::RegenerateToken(name) => session
                        .regenerate_access_token(&name, check)
                        .await
                        .map(|token| Done::Token(name, token)),
                    Action::RemoveToken(name) => session
                        .remove_access_token(&name, check)
                        .await
                        .map(|()| Done::TokenRemoved),
                }
            })
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(done) => {
                        log::debug!("account window: done");
                        this.pending = None;
                        this.close_check_dialog(window, cx);
                        this.done(done, &action, used, window, cx);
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
                                action,
                                method: challenge.method,
                                // Only a code typed in the dialog can be
                                // wrong: a kept one (see `AppSetup::check`)
                                // just gets asked for afresh.
                                wrong: wrong && asking,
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
                        log::debug!("account window: not done: {error}");
                        this.pending = None;
                        this.close_check_dialog(window, cx);
                        this.failed(&action, &error, window, cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// What an action got back, shown.
    fn done(
        &mut self,
        done: Done,
        action: &Action,
        check: Option<TwoFactorCode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match done {
            Done::Profile(profile) => {
                let password =
                    matches!(action, Action::Profile(changes) if changes.new_password.is_some());
                self.tell_workspace(&profile, cx);
                if password {
                    for input in [&self.new_password, &self.new_password_again] {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                }
                let (options, profile) = match &self.loaded {
                    // A save's answer may leave out how you log in: kept.
                    Loaded::Ready {
                        options,
                        profile: before,
                        ..
                    } => (
                        *options,
                        Profile {
                            has_password: profile.has_password || before.has_password,
                            two_factor_app: before.two_factor_app,
                            two_factor_email: before.two_factor_email,
                            ..profile
                        },
                    ),
                    _ => (AccountOptions::from_settings(&[]), profile),
                };
                self.show(profile, options, Refresh::Done, window, cx);
                self.store();
                self.outcome = Some(Outcome::Saved(if password {
                    "Password changed. Your other sessions are logged out."
                } else {
                    "Saved."
                }));
            }
            Done::StartedApp(setup) => {
                log::debug!("account window: 2FA by app: scan and confirm");
                let qr = qr_code(&setup.url);
                self.app_setup = Some(AppSetup {
                    setup,
                    qr,
                    check,
                    wrong: false,
                });
                self.open_security_dialog(window, cx);
            }
            Done::AppOn(codes) => {
                log::debug!(
                    "account window: 2FA by app is on, {} backup codes",
                    codes.len()
                );
                self.app_setup = None;
                self.set_two_factor(Some(true), None);
                self.set_codes_left(Some(codes.len() as u32));
                self.outcome = Some(Outcome::Saved("2FA with an app is on."));
                self.show_codes(codes, window, cx);
            }
            Done::StoppedEmailCodes => {
                log::debug!("account window: email codes are off");
                self.set_two_factor(None, Some(false));
                self.outcome = Some(Outcome::Saved("Email codes are off."));
            }
            Done::Token(name, token) => {
                log::debug!("account window: access token ready; showing it once");
                self.new_token = None;
                self.close_security_dialog(window, cx);
                self.shown_token = Some((name, token));
                self.open_security_dialog(window, cx);
                self.reload_tokens(window, cx);
            }
            Done::TokenRemoved => {
                log::debug!("account window: access token removed");
                self.outcome = Some(Outcome::Saved("Token removed."));
                self.reload_tokens(window, cx);
            }
        }
    }

    /// An action's error, shown.
    fn failed(&mut self, action: &Action, error: &Error, window: &mut Window, cx: &mut App) {
        match action {
            // A wrong code from the app: said in its dialog, which stays.
            Action::FinishApp(_) if is_wrong_code(error) => {
                if let Some(setup) = &mut self.app_setup {
                    setup.wrong = true;
                }
                self.app_code.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.focus(window, cx);
                });
            }
            // A name already used: said in its dialog, which stays.
            Action::MakeToken(..) if code_of(error) == Some("error-token-already-exists") => {
                if let Some(new_token) = &mut self.new_token {
                    new_token.taken = true;
                }
                self.token_name
                    .update(cx, |input, cx| input.focus(window, cx));
            }
            Action::MakeToken(..) | Action::RegenerateToken(_) | Action::RemoveToken(_) => {
                self.new_token = None;
                self.close_security_dialog(window, cx);
                self.outcome = Some(Outcome::Failed(format!("Not done: {error}")));
            }
            Action::Profile(_) => self.outcome = Some(Outcome::Failed(describe_error(error))),
            _ => self.outcome = Some(Outcome::Failed(describe_two_factor_error(error))),
        }
    }

    /// 2FA by app or by email turned on or off: the account as it now is,
    /// without touching what's typed in the profile.
    fn set_two_factor(&mut self, app: Option<bool>, email: Option<bool>) {
        if let Loaded::Ready { profile, .. } = &mut self.loaded {
            if let Some(app) = app {
                profile.two_factor_app = app;
            }
            if let Some(email) = email {
                profile.two_factor_email = email;
            }
        }
        self.store();
    }

    fn set_codes_left(&mut self, left: Option<u32>) {
        if let Some(security) = &mut self.security {
            security.codes_left = left;
        }
    }

    /// Set up… on the Security page.
    fn start_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy {
            self.run(Action::StartApp, None, window, cx);
        }
    }

    /// Turn on, in the setting-up dialog: the app's code.
    fn finish_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.app_code.read(cx).value().trim().to_owned();
        let Some(setup) = &self.app_setup else {
            return;
        };
        if code.is_empty() || self.busy {
            return;
        }
        let check = setup.check.clone();
        self.run(Action::FinishApp(code), check, window, cx);
    }

    /// Turn off… or New backup codes…: the dialog asking for a code.
    fn ask_for_app_code(
        &mut self,
        purpose: AppCodeFor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.ask_app_code = Some(AskAppCode {
            purpose,
            wrong: false,
        });
        self.open_security_dialog(window, cx);
    }

    /// The code asked for, used: 2FA by app off, or new backup codes.
    fn use_app_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = &self.ask_app_code else {
            return;
        };
        let code = self.app_code.read(cx).value().trim().to_owned();
        if code.is_empty() || self.busy {
            return;
        }
        let purpose = ask.purpose;
        log::debug!(
            "account window: 2FA by app: {}",
            match purpose {
                AppCodeFor::TurnOff => "turning it off",
                AppCodeFor::NewCodes => "new backup codes",
            }
        );
        self.busy = true;
        self.outcome = None;
        cx.notify();
        let session = self.session.clone();
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = tokio_bridge::run(async move {
                match purpose {
                    AppCodeFor::TurnOff => session.stop_app_two_factor(&code).await.map(|()| None),
                    AppCodeFor::NewCodes => session.new_backup_codes(&code).await.map(Some),
                }
            })
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(None) => {
                        log::debug!("account window: 2FA by app is off");
                        this.ask_app_code = None;
                        this.close_security_dialog(window, cx);
                        this.set_two_factor(Some(false), None);
                        this.set_codes_left(None);
                        this.outcome = Some(Outcome::Saved("2FA with an app is off."));
                    }
                    Ok(Some(codes)) => {
                        log::debug!("account window: {} new backup codes", codes.len());
                        this.ask_app_code = None;
                        this.close_security_dialog(window, cx);
                        this.set_codes_left(Some(codes.len() as u32));
                        this.outcome = Some(Outcome::Saved(
                            "New backup codes made; the old ones no longer work.",
                        ));
                        this.show_codes(codes, window, cx);
                    }
                    Err(error) if is_wrong_code(&error) => {
                        log::debug!("account window: that code was wrong");
                        if let Some(ask) = &mut this.ask_app_code {
                            ask.wrong = true;
                        }
                        this.app_code.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                            input.focus(window, cx);
                        });
                    }
                    Err(error) => {
                        log::debug!("account window: not done: {error}");
                        this.ask_app_code = None;
                        this.close_security_dialog(window, cx);
                        this.outcome = Some(Outcome::Failed(describe_two_factor_error(&error)));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Email codes on: needs no check, only a verified address.
    fn start_email_codes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        log::debug!("account window: turning email codes on");
        self.busy = true;
        self.outcome = None;
        cx.notify();
        let session = self.session.clone();
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result =
                tokio_bridge::run(async move { session.start_email_two_factor().await }).await;
            _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        log::debug!("account window: email codes are on");
                        this.set_two_factor(None, Some(true));
                        this.outcome = Some(Outcome::Saved("Email codes are on."));
                    }
                    Err(error) => {
                        log::debug!("account window: email codes not on: {error}");
                        this.outcome = Some(Outcome::Failed(describe_two_factor_error(&error)));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn stop_email_codes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy {
            self.run(Action::StopEmailCodes, None, window, cx);
        }
    }

    /// The backup codes, in their dialog.
    fn show_codes(&mut self, codes: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_security_dialog(window, cx);
        self.shown_codes = Some(codes);
        self.open_security_dialog(window, cx);
    }

    /// Save to file…, in the backup codes' dialog.
    fn save_codes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(codes) = self.shown_codes.clone() else {
            return;
        };
        let host = crate::login::host(self.session.client().server());
        let name = format!("rockchat backup codes ({host}).txt");
        let start = dirs::document_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let chosen = cx.prompt_for_new_path(&start, Some(&name));
        let text = codes_text(host, &codes);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                log::debug!("account window: backup codes not saved to a file");
                return;
            };
            let written = cx
                .background_spawn(async move { std::fs::write(&path, text).map(|()| path) })
                .await;
            _ = this.update(cx, |this, cx| {
                this.outcome = Some(match written {
                    Ok(path) => {
                        log::debug!("account window: backup codes saved to {path:?}");
                        Outcome::Saved("Backup codes saved.")
                    }
                    Err(error) => Outcome::Failed(format!("Couldn't save them: {error}.")),
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Request on the Your data page: asks for the export, then again every
    /// 30 seconds while this window is open, until it's ready.
    fn request_export(&mut self, full: bool, cx: &mut Context<Self>) {
        let kind = usize::from(full);
        log::debug!(
            "account window: asking for a data export ({})",
            export_name(full)
        );
        let user_id = self.session.credentials().user_id.clone();
        let mut asked = match cx.try_global::<AskedExports>() {
            Some(AskedExports(user, asked)) if *user == user_id => *asked,
            _ => [false; 2],
        };
        asked[kind] = true;
        cx.set_global(AskedExports(user_id, asked));
        self.exports[kind] = Export::Preparing;
        cx.notify();
        let session = self.session.clone();
        self._exports[kind] = Some(cx.spawn(async move |this, cx| {
            loop {
                let asked = session.clone();
                let result =
                    tokio_bridge::run(async move { asked.request_data_export(full).await }).await;
                let ready = matches!(&result, Ok(export) if export.is_ready());
                let stop = ready || result.is_err();
                let kept = this.update(cx, |this, cx| {
                    this.exports[kind] = match result {
                        Ok(export) => {
                            log::debug!(
                                "account window: data export ({}): {}{}",
                                export_name(full),
                                export.status,
                                if export.new { ", asked just now" } else { "" }
                            );
                            match export.path {
                                Some(path) => Export::Ready(path, None),
                                None if export.status == "skipped" => Export::Failed(
                                    "The server gave up on it; try again tomorrow.".into(),
                                ),
                                None => Export::Preparing,
                            }
                        }
                        Err(error) => {
                            log::debug!("account window: data export not asked for: {error}");
                            Export::Failed(format!("Couldn't ask for it: {error}"))
                        }
                    };
                    cx.notify();
                });
                if stop || kept.is_err() {
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
            }
        }));
    }

    /// Save… on a ready export: where to, then the download.
    fn save_export(&mut self, full: bool, window: &mut Window, cx: &mut Context<Self>) {
        let kind = usize::from(full);
        let Export::Ready(path, _) = self.exports[kind].clone() else {
            return;
        };
        let username = match &self.loaded {
            Loaded::Ready { profile, .. } => profile.username.clone(),
            _ => "rocket.chat".into(),
        };
        let date = jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%Y-%m-%d")
            .to_string();
        let name = format!("{username} data ({}) {date}.zip", export_name(full));
        let start = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let chosen = cx.prompt_for_new_path(&start, Some(&name));
        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(file))) = chosen.await else {
                log::debug!("account window: data export not saved");
                return;
            };
            _ = this.update(cx, |this, cx| {
                this.exports[kind] = Export::Saving;
                cx.notify();
            });
            log::debug!("account window: downloading the data export to {file:?}");
            let from = path.clone();
            let downloaded =
                tokio_bridge::run(async move { session.download_path(&from).await }).await;
            let written = match downloaded {
                Ok(download) => {
                    let to = file.clone();
                    cx.background_spawn(async move { std::fs::write(&to, download.bytes) })
                        .await
                        .map_err(|error| format!("Couldn't save it: {error}."))
                }
                Err(error) => Err(format!("Couldn't download it: {error}")),
            };
            _ = this.update(cx, |this, cx| {
                this.exports[kind] = match written {
                    Ok(()) => {
                        log::debug!("account window: data export saved");
                        Export::Ready(path, Some(file.display().to_string()))
                    }
                    Err(error) => {
                        log::debug!("account window: data export not saved: {error}");
                        this.outcome = Some(Outcome::Failed(error));
                        Export::Ready(path, None)
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// The token list again, after a change.
    fn reload_tokens(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let tokens = tokio_bridge::run(async move { list_tokens(&session).await }).await;
            _ = this.update(cx, |this, cx| {
                this.tokens = tokens;
                cx.notify();
            });
        })
        .detach();
    }

    /// New token…: its dialog, asking for a name.
    fn ask_token_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        log::debug!("account window: a new access token");
        self.new_token = Some(NewToken {
            ignore_two_factor: false,
            taken: false,
        });
        self.token_name
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.open_security_dialog(window, cx);
    }

    /// Make, in the new token's dialog.
    fn make_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(new_token) = &mut self.new_token else {
            return;
        };
        let name = self.token_name.read(cx).value().trim().to_owned();
        if name.is_empty() || self.busy {
            return;
        }
        new_token.taken = false;
        let ignore = new_token.ignore_two_factor;
        self.run(Action::MakeToken(name, ignore), None, window, cx);
    }

    /// Regenerate… or Remove… on a token: asked first, as it can't be undone.
    fn confirm_token(
        &mut self,
        name: String,
        remove: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let name = name.clone();
            let (title, text, button) = if remove {
                (
                    format!("Remove “{name}”?"),
                    "Anything using this token can no longer get in.",
                    "Remove",
                )
            } else {
                (
                    format!("Regenerate “{name}”?"),
                    "It gets a new token; anything using the old one can no longer get in.",
                    "Regenerate",
                )
            };
            alert
                .title(title)
                .description(text)
                .show_cancel(true)
                .ok_text(button)
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let name = name.clone();
                    _ = this.update(cx, |account, cx| {
                        let action = if remove {
                            Action::RemoveToken(name)
                        } else {
                            Action::RegenerateToken(name)
                        };
                        account.run(action, None, window, cx);
                    });
                    true
                })
        });
    }

    fn close_security_dialog(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(id) = self.security_dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    /// The 2FA dialog for what's going on: setting up, asking for a code,
    /// or the backup codes. Built again on every frame it shows.
    fn open_security_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.new_token.is_some() {
            self.token_name
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.app_code.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        }
        let this = cx.entity().downgrade();
        let app_code = self.app_code.clone();
        let token_name = self.token_name.clone();
        let id = window.open_dialog(cx, move |dialog, _, cx| {
            let Some(account) = this.upgrade() else {
                return dialog;
            };
            let account = account.read(cx);
            let dialog = dialog.font(crate::fonts::ui(cx)).on_close({
                let this = this.clone();
                move |_, _, cx| {
                    _ = this.update(cx, |account, cx| account.security_dialog_closed(cx));
                }
            });
            // Enter does what the dialog's main button does; it stays open
            // while the server answers. With the backup codes, it's Done.
            let dialog = dialog.on_ok({
                let this = this.clone();
                move |_, window, cx| {
                    let mut close = false;
                    _ = this.update(cx, |account, cx| {
                        if account.app_setup.is_some() {
                            account.finish_app(window, cx);
                        } else if account.ask_app_code.is_some() {
                            account.use_app_code(window, cx);
                        } else if account.new_token.is_some() {
                            account.make_token(window, cx);
                        } else {
                            close = true;
                        }
                    });
                    close
                }
            });
            if let Some(setup) = &account.app_setup {
                setup_dialog(dialog, setup, &app_code, account.busy, this.clone(), cx)
            } else if let Some(ask) = &account.ask_app_code {
                ask_code_dialog(dialog, ask, &app_code, account.busy, this.clone(), cx)
            } else if let Some(codes) = &account.shown_codes {
                codes_dialog(dialog, codes, this.clone(), cx)
            } else if let Some(new_token) = &account.new_token {
                new_token_dialog(
                    dialog,
                    new_token,
                    &token_name,
                    account.busy,
                    this.clone(),
                    cx,
                )
            } else if let Some((name, token)) = &account.shown_token {
                let user_id = account.session.credentials().user_id.clone();
                token_dialog(dialog, name, token, &user_id, this.clone(), cx)
            } else {
                dialog
            }
        });
        self.security_dialog = Some(id);
    }

    /// The 2FA dialog closed by Escape or a click outside: given up on.
    fn security_dialog_closed(&mut self, cx: &mut Context<Self>) {
        self.security_dialog = None;
        if self.app_setup.take().is_some() {
            log::debug!("account window: setting up 2FA by app given up");
            self.outcome = Some(Outcome::Saved("Not set up: 2FA with an app is still off."));
        }
        self.ask_app_code = None;
        self.shown_codes = None;
        self.new_token = None;
        self.shown_token = None;
        cx.notify();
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
            .children(pages)
    }

    /// A row like the settings window's: the title and a line under it on
    /// the left, the control on the right.
    fn row(
        &self,
        title: impl Into<SharedString>,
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
                    .child(div().text_sm().font_medium().child(title.into()))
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

    /// Above any page, if the account shown couldn't be brought up to date.
    fn not_refreshed(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Loaded::Ready {
            refresh: Refresh::Failed(why),
            ..
        } = &self.loaded
        else {
            return None;
        };
        Some(
            div()
                .pt_4()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(why.clone()),
                )
                .child(
                    Button::new("retry-refresh")
                        .outline()
                        .small()
                        .label("Try again")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.load(window, cx);
                            cx.notify();
                        })),
                ),
        )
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
                                .disabled(self.locked())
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
                                .disabled(self.locked())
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
                                    .disabled(self.locked())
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

    fn security_page(
        &self,
        profile: &Profile,
        options: &AccountOptions,
        cx: &mut Context<Self>,
    ) -> Div {
        let muted = cx.theme().muted_foreground;
        let note = |text: &'static str| div().pt_2().text_sm().text_color(muted).child(text);
        let mut page = div().flex().flex_col().child(Self::heading("Security"));
        if !options.two_factor_app && !options.two_factor_email {
            return page.child(note(
                "Your server doesn't offer two-factor authentication (2FA).",
            ));
        }
        // Only ever as the server has it now, not as stored.
        let Some(security) = &self.security else {
            return match &self.loaded {
                // Said above the page, with a way to try again.
                Loaded::Ready {
                    refresh: Refresh::Failed(_),
                    ..
                } => page,
                _ => page.child(note("Loading…")),
            };
        };
        let supported = security.supported;
        // Said while it's needed: gone once either kind is on.
        let has = (options.two_factor_app && profile.two_factor_app)
            || (options.two_factor_email && profile.two_factor_email);
        if security.required && !has {
            page = page.child(
                Alert::warning(
                    "required-2fa",
                    "Your server requires two-factor authentication (2FA).",
                )
                .small(),
            );
        }
        if !supported {
            page = page.child(note(
                "Turning 2FA on or off from here needs Rocket.Chat 8.8 or newer; \
                 on this server, use its web page.",
            ));
        }
        let busy = self.busy;
        let switch_cell = |choice: ButtonGroup| div().flex().justify_end().child(choice);
        if options.two_factor_app {
            let on = profile.two_factor_app;
            let switch = on_off("app-2fa", on, busy || !supported, false).on_click(cx.listener(
                move |this, clicked: &Vec<usize>, window, cx| match clicked.first() {
                    Some(0) if !on => this.start_app(window, cx),
                    Some(1) if on => this.ask_for_app_code(AppCodeFor::TurnOff, window, cx),
                    _ => {}
                },
            ));
            page = page.child(self.row(
                "Authenticator app",
                "Login will require a one-time code from an authenticator app.".into(),
                switch_cell(switch),
                cx,
            ));
            if on {
                let description = match security.codes_left {
                    Some(1) => "1 left. Each logs you in once, if you lose your phone.".to_owned(),
                    Some(left) => {
                        format!("{left} left. Each logs you in once, if you lose your phone.")
                    }
                    None => "Each logs you in once, if you lose your phone.".to_owned(),
                };
                let button = div().flex().justify_end().when(supported, |cell| {
                    cell.child(
                        Button::new("new-codes")
                            .outline()
                            .small()
                            .label("New codes…")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.ask_for_app_code(AppCodeFor::NewCodes, window, cx)
                            })),
                    )
                });
                page = page.child(self.row("Backup codes", description, button, cx));
            }
        }
        if options.two_factor_email {
            let on = profile.two_factor_email;
            let email = profile.email.as_ref();
            let verified = email.is_some_and(|email| email.verified);
            let description = match email {
                None if !on => "Needs an email address, on the Profile page.".to_owned(),
                Some(email) if !on && !email.verified => format!(
                    "Needs a verified email address: {} isn't verified yet.",
                    email.address
                ),
                Some(email) => format!(
                    "Login will require a one-time code sent to {}.",
                    email.address
                ),
                None => "Login will require a one-time code sent to your email.".to_owned(),
            };
            let switch = on_off("email-2fa", on, busy || !supported, !on && !verified).on_click(
                cx.listener(
                    move |this, clicked: &Vec<usize>, window, cx| match clicked.first() {
                        Some(0) if !on => this.start_email_codes(window, cx),
                        Some(1) if on => this.stop_email_codes(window, cx),
                        _ => {}
                    },
                ),
            );
            page = page.child(self.row("Email codes", description, switch_cell(switch), cx));
        }
        page
    }

    fn data_page(&self, options: &AccountOptions, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let allowed = options.download_data;
        let mut page = div()
            .flex()
            .flex_col()
            .child(Self::heading("Your data"))
            .child(
                div()
                    .pb_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .text_color(muted)
                    .child(if allowed {
                        "The server prepares an export in the background, usually within a few \
                     minutes, and emails you a link too. You can ask for each once a day."
                    } else {
                        "Your server doesn't allow exporting your data."
                    }),
            );
        for full in [false, true] {
            let kind = usize::from(full);
            let (title, about) = if full {
                (
                    "Export my data (JSON)",
                    "Your data in machine-readable format.",
                )
            } else {
                (
                    "Download my data (HTML)",
                    "Your data in human-readable format.",
                )
            };
            let state = &self.exports[kind];
            let description = match state {
                Export::NotAsked => about.to_owned(),
                Export::Preparing => format!("{about} Being prepared…"),
                Export::Ready(_, None) => format!("{about} Ready."),
                Export::Ready(_, Some(file)) => format!("{about} Saved to {file}."),
                Export::Saving => format!("{about} Saving…"),
                Export::Failed(error) => format!("{about} {error}"),
            };
            let id = |name: &str| SharedString::from(format!("{name}-{kind}"));
            let button = match state {
                Export::NotAsked | Export::Failed(_) => Button::new(id("request"))
                    .outline()
                    .small()
                    .label("Request")
                    .disabled(!allowed || self.locked())
                    .on_click(cx.listener(move |this, _, _, cx| this.request_export(full, cx))),
                Export::Preparing => Button::new(id("preparing"))
                    .outline()
                    .small()
                    .label("Preparing")
                    .loading(true)
                    .disabled(true),
                Export::Ready(..) => Button::new(id("save"))
                    .primary()
                    .small()
                    .label("Save…")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.save_export(full, window, cx)),
                    ),
                Export::Saving => Button::new(id("saving"))
                    .primary()
                    .small()
                    .label("Saving")
                    .loading(true)
                    .disabled(true),
            };
            let control = div().flex().justify_end().child(button);
            page = page.child(self.row(title, description, control, cx));
        }
        page
    }

    fn tokens_page(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let allowed = !matches!(self.tokens, Tokens::NotAllowed);
        let busy = self.locked();
        let mut page =
            div()
                .flex()
                .flex_col()
                .child(Self::heading("Access tokens"))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_6()
                        .pb_3()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(div().flex_1().min_w_0().text_sm().text_color(muted).child(
                            if allowed {
                                "Tokens let scripts and other apps use your account \
                                 without your password. Each is shown once, when made."
                            } else {
                                "Your server doesn't allow you to manage your own access tokens."
                            },
                        ))
                        .child(
                            Button::new("new-token")
                                .outline()
                                .small()
                                .label("New token…")
                                .disabled(busy || !matches!(self.tokens, Tokens::Listed(_)))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.ask_token_name(window, cx)
                                })),
                        ),
                );
        let note = |text: String| div().pt_3().text_sm().text_color(muted).child(text);
        match &self.tokens {
            Tokens::Loading => page = page.child(note("Loading…".into())),
            Tokens::NotAllowed => {}
            Tokens::Failed(error) => {
                page = page.child(note(format!("Couldn't load them: {error}")))
            }
            Tokens::Listed(tokens) if tokens.is_empty() => {
                page = page.child(note("You have none.".into()))
            }
            Tokens::Listed(tokens) => {
                for token in tokens {
                    let made = token
                        .created_at
                        .to_zoned_datetime(jiff::tz::TimeZone::system())
                        .strftime("%b %-d, %Y");
                    let mut description = format!("Made {made} · ends in {}", token.last_part);
                    if token.ignores_two_factor {
                        description.push_str(" · skips 2FA");
                    }
                    let (regenerate, remove) = (token.name.clone(), token.name.clone());
                    let buttons = div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!("regen-{}", token.name)))
                                .outline()
                                .small()
                                .label("Regenerate…")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_token(regenerate.clone(), false, window, cx)
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("remove-{}", token.name)))
                                .outline()
                                .small()
                                .label("Remove…")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_token(remove.clone(), true, window, cx)
                                })),
                        );
                    page = page.child(self.row(token.name.clone(), description, buttons, cx));
                }
            }
        }
        page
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
        // Why Save can't be clicked yet, once there's something to save.
        let waiting = matches!(
            self.loaded,
            Loaded::Ready {
                refresh: Refresh::Waiting,
                ..
            }
        ) && match self.page {
            Page::Profile => !self.profile_changes(cx).is_empty(),
            Page::Password => !self.new_password.read(cx).value().is_empty(),
            Page::Security | Page::Tokens | Page::Data => false,
        };
        let message = message.or_else(|| {
            waiting.then(|| {
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Refreshing your account…")
            })
        });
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
                            .disabled(!changed || self.locked())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_profile(window, cx)),
                            ),
                    )
            }
            Page::Password => {
                let possible = match &self.loaded {
                    Loaded::Ready {
                        profile, options, ..
                    } => profile.has_password && options.change_password,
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
                            .disabled(!typed || self.locked())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.change_password(window, cx)),
                            ),
                    )
                })
            }
            // Their buttons are in their rows.
            Page::Security | Page::Tokens | Page::Data => div(),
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

/// What becomes of a field when the fresh account arrives.
#[derive(Debug, PartialEq, Eq)]
enum Refreshed {
    /// Nothing to do: the server has what it had.
    Same,
    /// Not typed in, and changed on the server.
    Replace,
    /// Typed in: that stays, and is compared with the fresh value from now on.
    KeepTyped,
}

/// For a field with `typed` in it that started with `starting`, when the
/// account had `before` and now has `fresh`.
fn refreshed(typed: &str, starting: &str, before: &str, fresh: &str) -> Refreshed {
    if before == fresh {
        Refreshed::Same
    } else if typed == starting {
        Refreshed::Replace
    } else {
        Refreshed::KeepTyped
    }
}

/// A picture as GPUI draws it, in the format the server said; PNG if it
/// didn't.
fn picture(content_type: Option<&str>, bytes: Vec<u8>) -> Arc<Image> {
    let format = content_type
        .and_then(|kind| kind.split(';').next())
        .and_then(|kind| ImageFormat::from_mime_type(kind.trim()))
        .unwrap_or(ImageFormat::Png);
    Arc::new(Image::from_bytes(format, bytes))
}

/// What the Security page needs besides the profile, asked all at once.
async fn load_security(session: &Session, two_factor_app: bool, mine: &[String]) -> Security {
    let client = session.client();
    let codes = async {
        match two_factor_app {
            true => session.backup_codes_left().await.ok(),
            false => None,
        }
    };
    let (info, roles, codes_left) = tokio::join!(client.server_info(), session.roles(), codes);
    Security {
        // 2FA's REST calls came in 8.8; a server that won't say is given
        // the benefit of the doubt.
        supported: info.map_or(true, |info| info.is_at_least(8, 8)),
        codes_left,
        // If the roles can't be read, nothing is said.
        required: roles.is_ok_and(|roles| {
            roles
                .iter()
                .any(|role| role.requires_two_factor && mine.contains(&role.id))
        }),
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

/// An On / Off choice, as Settings has them; `no_on` greys out On alone.
fn on_off(id: &'static str, on: bool, disabled: bool, no_on: bool) -> ButtonGroup {
    ButtonGroup::new(id)
        .outline()
        .small()
        .w(px(216.))
        .disabled(disabled)
        .child(
            Button::new("on")
                .flex_1()
                .min_w_0()
                .label("On")
                .selected(on)
                .disabled(no_on),
        )
        .child(
            Button::new("off")
                .flex_1()
                .min_w_0()
                .label("Off")
                .selected(!on),
        )
}

/// An export's kind, as its page names it.
fn export_name(full: bool) -> &'static str {
    if full { "JSON" } else { "HTML" }
}

/// Your access tokens, or why there are none to show.
async fn list_tokens(session: &Session) -> Tokens {
    match session.access_tokens().await {
        Ok(tokens) => Tokens::Listed(tokens),
        // Without the permission: the code only in the sentence (8.9).
        Err(Error::Api(api)) if api.code().contains("error-unauthorized") => {
            log::debug!("account window: no access tokens allowed");
            Tokens::NotAllowed
        }
        Err(error) => {
            log::debug!("account window: couldn't list access tokens: {error}");
            Tokens::Failed(error.to_string())
        }
    }
}

/// The server's code for an error, if it gave one.
fn code_of(error: &Error) -> Option<&str> {
    match error {
        Error::Api(api) => Some(api.code()),
        _ => None,
    }
}

/// Making an access token: its name, and whether it skips 2FA.
fn new_token_dialog(
    dialog: Dialog,
    new_token: &NewToken,
    name: &Entity<InputState>,
    busy: bool,
    this: WeakEntity<AccountWindow>,
    cx: &App,
) -> Dialog {
    let theme = cx.theme();
    let (toggle, cancel, make) = (this.clone(), this.clone(), this);
    dialog
        .w(px(420.))
        .title("New access token")
        .child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(explanation(
                    "A name, to tell it apart from your others:",
                    cx,
                ))
                .child(Input::new(name))
                .when(new_token.taken, |body| {
                    body.child(
                        div()
                            .text_sm()
                            .text_color(theme.danger)
                            .child("You already have a token with that name."),
                    )
                })
                .child(
                    Checkbox::new("skip-2fa")
                        .label("Skip two-factor authentication when it's used")
                        .checked(new_token.ignore_two_factor)
                        .on_click(move |checked: &bool, _, cx| {
                            let checked = *checked;
                            _ = toggle.update(cx, |account, cx| {
                                if let Some(new_token) = &mut account.new_token {
                                    new_token.ignore_two_factor = checked;
                                }
                                cx.notify();
                            });
                        }),
                ),
        )
        .footer(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("cancel-token")
                        .ghost()
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            _ = cancel.update(cx, |account, cx| {
                                account.close_security_dialog(window, cx);
                                account.security_dialog_closed(cx);
                            });
                        }),
                )
                .child(
                    Button::new("make-token")
                        .primary()
                        .label("Make")
                        .loading(busy)
                        .on_click(move |_, window, cx| {
                            _ = make.update(cx, |account, cx| account.make_token(window, cx));
                        }),
                ),
        )
}

/// A token just made or regenerated, shown once, with the user id that
/// goes with it.
fn token_dialog(
    dialog: Dialog,
    name: &str,
    token: &str,
    user_id: &str,
    this: WeakEntity<AccountWindow>,
    cx: &App,
) -> Dialog {
    let theme = cx.theme();
    let value = |id: &'static str, label: &'static str, text: &str| {
        let text = text.to_owned();
        let copy = text.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(explanation(label, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .bg(theme.muted)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(theme.mono_font_family.clone())
                            .text_sm()
                            .child(text),
                    )
                    .child(Clipboard::new(id).value(copy).label("Copy").xsmall()),
            )
    };
    dialog
        .w(px(460.))
        .title(format!("Your token “{name}”"))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(explanation(
                    "Copy it now: it won't be shown again. It goes with your user ID \
                     (the X-Auth-Token and X-User-Id headers).",
                    cx,
                ))
                .child(value("copy-token", "Token", token))
                .child(value("copy-user-id", "Your user ID", user_id)),
        )
        .footer(
            div().flex().justify_end().child(
                Button::new("token-done")
                    .primary()
                    .label("Done")
                    .on_click(move |_, window, cx| {
                        _ = this.update(cx, |account, cx| {
                            account.close_security_dialog(window, cx);
                            account.security_dialog_closed(cx);
                        });
                    }),
            ),
        )
}

/// Whether `error` is the server saying a code from the app was wrong.
fn is_wrong_code(error: &Error) -> bool {
    matches!(error, Error::Api(api) if api.code() == "invalid-totp")
}

/// A 2FA change's error, in words.
fn describe_two_factor_error(error: &Error) -> String {
    match error {
        Error::Api(api) => match api.code() {
            "error-invalid-user" if api.error.contains("verify") => {
                "Verify your email address first: the server sent a link when you set it.".into()
            }
            "invalid-totp" => "That code didn't work.".into(),
            _ => format!("Not done: {error}"),
        },
        _ => format!("Not done: {error}"),
    }
}

/// A QR code holding `data`, as an image to show and its size: black on
/// white with the margin scanners need, 8 pixels a square, shown at 4
/// points a square (sharp on a high-density screen).
fn qr_code(data: &str) -> Option<(Arc<Image>, Pixels)> {
    const SCALE: usize = 8;
    const MARGIN: usize = 4;
    let code = qrcode::QrCode::new(data.as_bytes()).ok()?;
    let width = code.width();
    let side = (width + 2 * MARGIN) * SCALE;
    let mut picture = image::GrayImage::from_pixel(side as u32, side as u32, image::Luma([255]));
    for (i, color) in code.to_colors().into_iter().enumerate() {
        if color != qrcode::Color::Dark {
            continue;
        }
        let (x, y) = ((i % width + MARGIN) * SCALE, (i / width + MARGIN) * SCALE);
        for dy in 0..SCALE {
            for dx in 0..SCALE {
                picture.put_pixel((x + dx) as u32, (y + dy) as u32, image::Luma([0]));
            }
        }
    }
    let mut png = Vec::new();
    picture
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    let image = Arc::new(Image::from_bytes(ImageFormat::Png, png));
    Some((image, px((side / 2) as f32)))
}

/// The secret in groups of four, easier to type.
fn grouped(secret: &str) -> String {
    secret
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The backup codes as a file says them.
fn codes_text(host: &str, codes: &[String]) -> String {
    let mut text = format!(
        "rockchat: backup codes for {host}\n\
         Each logs you in once instead of a code from your authenticator app.\n\n"
    );
    for code in codes {
        text.push_str(code);
        text.push('\n');
    }
    text
}

/// A line of muted text, as the dialogs explain themselves.
fn explanation(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// Setting up 2FA with an app: the QR code, the key, and the app's code.
fn setup_dialog(
    dialog: Dialog,
    setup: &AppSetup,
    app_code: &Entity<InputState>,
    busy: bool,
    this: WeakEntity<AccountWindow>,
    cx: &App,
) -> Dialog {
    let theme = cx.theme();
    let secret = setup.setup.secret.clone();
    let (cancel, turn_on) = (this.clone(), this);
    let qr = setup.qr.clone().map(|(image, size)| {
        div()
            .flex()
            .justify_center()
            .child(img(image).size(size).rounded(px(6.)))
    });
    dialog
        .w(px(440.))
        .title("Set up an authenticator app")
        .child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(explanation(
                    "Scan this with an authenticator app on your phone:",
                    cx,
                ))
                .children(qr)
                .child(explanation("Or type this key in:", cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded(px(6.))
                        .bg(theme.muted)
                        .child(
                            // Wraps between the groups rather than run out
                            // of the dialog.
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(theme.mono_font_family.clone())
                                .text_sm()
                                .child(grouped(&secret)),
                        )
                        .child(
                            Clipboard::new("copy-key")
                                .value(secret.clone())
                                .label("Copy")
                                .xsmall(),
                        ),
                )
                .child(explanation("Then enter the code the app shows:", cx))
                .child(Input::new(app_code))
                .when(setup.wrong, |body| {
                    body.child(div().text_sm().text_color(theme.danger).child(
                        "That code didn't work: check the phone's clock, or wait for the next code.",
                    ))
                }),
        )
        .footer(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("cancel-setup")
                        .ghost()
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            _ = cancel.update(cx, |account, cx| {
                                account.close_security_dialog(window, cx);
                                account.security_dialog_closed(cx);
                            });
                        }),
                )
                .child(
                    Button::new("turn-on")
                        .primary()
                        .label("Turn on")
                        .loading(busy)
                        .on_click(move |_, window, cx| {
                            _ = turn_on.update(cx, |account, cx| account.finish_app(window, cx));
                        }),
                ),
        )
}

/// Asking for a code from the app: to turn it off, or for new backup codes.
fn ask_code_dialog(
    dialog: Dialog,
    ask: &AskAppCode,
    app_code: &Entity<InputState>,
    busy: bool,
    this: WeakEntity<AccountWindow>,
    cx: &App,
) -> Dialog {
    let theme = cx.theme();
    let (title, text, button) = match ask.purpose {
        AppCodeFor::TurnOff => (
            "Turn off 2FA with an app",
            "Enter a code from your authenticator app, or a backup code.",
            "Turn off",
        ),
        AppCodeFor::NewCodes => (
            "New backup codes",
            "Enter a code from your authenticator app. Your old backup codes will stop working.",
            "Make new codes",
        ),
    };
    let (cancel, go) = (this.clone(), this);
    dialog
        .w(px(400.))
        .title(title)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(explanation(text, cx))
                .child(Input::new(app_code))
                .when(ask.wrong, |body| {
                    body.child(
                        div()
                            .text_sm()
                            .text_color(theme.danger)
                            .child("That code didn't work."),
                    )
                }),
        )
        .footer(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(Button::new("cancel-code").ghost().label("Cancel").on_click(
                    move |_, window, cx| {
                        _ = cancel.update(cx, |account, cx| {
                            account.close_security_dialog(window, cx);
                            account.security_dialog_closed(cx);
                        });
                    },
                ))
                .child(
                    Button::new("use-code")
                        .primary()
                        .label(button)
                        .loading(busy)
                        .on_click(move |_, window, cx| {
                            _ = go.update(cx, |account, cx| account.use_app_code(window, cx));
                        }),
                ),
        )
}

/// The backup codes, shown once.
fn codes_dialog(
    dialog: Dialog,
    codes: &[String],
    this: WeakEntity<AccountWindow>,
    cx: &App,
) -> Dialog {
    let theme = cx.theme();
    let all = codes.join("\n");
    let (save, done) = (this.clone(), this);
    // The codes, with Copy in the box's top right corner.
    let grid = div()
        .relative()
        .rounded(px(6.))
        .bg(theme.muted)
        .child(
            div()
                .grid()
                .grid_cols(2)
                .gap_x_6()
                .gap_y_1()
                .pl_4()
                .pr_10()
                .py_3()
                .font_family(theme.mono_font_family.clone())
                .children(codes.iter().map(|code| div().child(code.clone()))),
        )
        .child(
            div().absolute().top_1().right_1().child(
                Clipboard::new("copy-codes")
                    .value(all)
                    .tooltip("Copy them all")
                    .small(),
            ),
        );
    dialog
        .w(px(420.))
        .title("Your backup codes")
        .child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(explanation(
                    "If you lose your phone, each of these logs you in once instead of a code \
                     from the app. Keep them somewhere safe: they won't be shown again.",
                    cx,
                ))
                .child(grid),
        )
        .footer(
            div()
                .flex()
                .justify_between()
                .w_full()
                .child(
                    Button::new("save-codes")
                        .outline()
                        .label("Save to file…")
                        .on_click(move |_, window, cx| {
                            _ = save.update(cx, |account, cx| account.save_codes(window, cx));
                        }),
                )
                .child(Button::new("codes-done").primary().label("Done").on_click(
                    move |_, window, cx| {
                        _ = done.update(cx, |account, cx| {
                            account.close_security_dialog(window, cx);
                            account.security_dialog_closed(cx);
                        });
                    },
                )),
        )
}

/// A save's error, in words.
fn describe_refresh_error(error: &Error) -> String {
    match error {
        Error::Http(_) => "Couldn't reach the server to refresh your account.".into(),
        _ => format!("Couldn't refresh your account: {error}"),
    }
}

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
                let Loaded::Ready {
                    profile, options, ..
                } = &self.loaded
                else {
                    unreachable!()
                };
                match self.page {
                    Page::Profile => self.profile_page(profile, options, cx),
                    Page::Password => self.password_page(profile, options, cx),
                    Page::Security => {
                        let (profile, options) = (profile.clone(), *options);
                        self.security_page(&profile, &options, cx)
                    }
                    Page::Tokens => self.tokens_page(cx),
                    Page::Data => {
                        let options = *options;
                        self.data_page(&options, cx)
                    }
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
            .children(self.not_refreshed(cx))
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

    #[test]
    fn a_refresh_keeps_whats_typed() {
        use super::{Refreshed, refreshed};
        assert_eq!(refreshed("Al", "Al", "Al", "Al"), Refreshed::Same);
        assert_eq!(refreshed("Alice", "Al", "Al", "Al"), Refreshed::Same);
        assert_eq!(refreshed("Al", "Al", "Al", "Ally"), Refreshed::Replace);
        assert_eq!(refreshed("Alice", "Al", "Al", "Ally"), Refreshed::KeepTyped);
        // The field may show a value its own way (say, without its line
        // breaks): still not typed in.
        assert_eq!(refreshed("a b", "a b", "a\nb", "c"), Refreshed::Replace);
    }

    #[test]
    fn two_factor_helpers() {
        assert_eq!(super::grouped("JBSWY3DPEHPK3PXP"), "JBSW Y3DP EHPK 3PXP");
        assert_eq!(super::grouped("ABCDEF"), "ABCD EF");
        let (_, size) =
            super::qr_code("otpauth://totp/Rocket.Chat:bob?secret=JBSWY3DPEHPK3PXP").unwrap();
        // 4 points a square, with a margin of 4 squares a side.
        assert!(f32::from(size) >= (21. + 8.) * 4.);
        let text = super::codes_text("chat.example.com", &["aaaa1111".into(), "bbbb2222".into()]);
        assert!(text.starts_with("rockchat: backup codes for chat.example.com\n"));
        assert!(text.ends_with("aaaa1111\nbbbb2222\n"));
    }
}
