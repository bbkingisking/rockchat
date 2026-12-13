//! The login screen: server, username and password on one card, then a
//! 2FA code if the server asks for one (it only says so once the password
//! is right, so the code can't be on the first card). Behind it, the night
//! sky (`night_sky`).
//!
//! A successful login is saved (see `saved_session`) and checked again on the
//! next launch ([`Login::restore`]), so the user only logs in once.
//!
//! Forgot the password? A link under the form asks the server to email a
//! reset link (`Stage::ForgotPassword`); the new password is set on the
//! server's web page, then used here.
//!
//! When the user is in, `Login` emits [`LoggedIn`] and its job is done: whoever
//! listens decides what comes next.

use std::rc::Rc;

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{
    Input, InputContentType, InputEvent, InputState, OtpEvent, OtpInput, OtpState,
};
use gpui_kit::component::label::Label;
use gpui_kit::*;
use rocketchat_api::auth::LoginRequest;
use rocketchat_api::error::ApiErrorKind;
use rocketchat_api::user::User;
use rocketchat_api::{Client, Error, Session};

use crate::cache::{self, Cache};
use crate::night_sky::{FormBounds, NightSky};
use crate::saved_session::SavedSession;
use crate::tokio_bridge;

/// Emitted once the user is in, by logging in or by restoring a saved session.
pub struct LoggedIn {
    pub session: Session,
    pub user: User,
    /// Something worth telling the user, though not stopping them (e.g. the
    /// login couldn't be saved for next time).
    pub notice: Option<SharedString>,
    /// The cache, already open when restoring at launch, so the workspace
    /// shows the stored rooms from its first frame; otherwise still closed,
    /// for the workspace to open.
    pub cache: Rc<Cache>,
}

// Declares that `Login` emits `LoggedIn` events, so others can subscribe to it.
impl EventEmitter<LoggedIn> for Login {}

/// Where the user is in the login flow.
enum Stage {
    /// On launch: checking whether a saved session still works. `quietly`
    /// while it's only the keychain and the disk, which take a blink: the
    /// window stays empty rather than flash the login card. Once the server
    /// has to be asked, "Signing in…".
    Restoring { quietly: bool },
    /// Asking for the server, username and password.
    Form,
    /// The password was right; the server wants a 2FA code too.
    TwoFactor { client: Client },
    /// Asking for the email to send a password reset link to.
    ForgotPassword,
    /// The server took the reset request: check your email.
    ResetSent { email: String, server: String },
}

pub struct Login {
    stage: Stage,
    // Each input's text and cursor live in an entity, so they survive re-renders.
    server: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    /// Where to send a password reset link.
    email: Entity<InputState>,
    /// The 2FA code, one box per digit.
    code: Entity<OtpState>,
    /// The last thing that went wrong, shown under the form.
    error: Option<SharedString>,
    /// A request is in flight: buttons show a spinner, and submitting again does nothing.
    busy: bool,
    /// The request in flight. Kept because dropping a `Task` cancels it.
    _request: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    /// The background, and where the card is for its arcs to keep clear of.
    sky: Entity<NightSky>,
    form_bounds: FormBounds,
}

impl Login {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Filled in from the environment, if set: for trying things against
        // the dummy server (see examples/dummy) without typing.
        let env = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| std::env::var(name).ok())
                .unwrap_or_default()
        };
        let (server, username, password) = (
            env(&["ROCKCHAT_SERVER", "RC_URL"]),
            env(&["ROCKCHAT_USERNAME"]),
            env(&["ROCKCHAT_PASSWORD"]),
        );
        if !(server.is_empty() && username.is_empty() && password.is_empty()) {
            log::debug!("login: fields filled in from the environment");
        }
        let server = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("chat.example.com")
                .default_value(server)
        });
        let username = cx.new(|cx| InputState::new(window, cx).default_value(username));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .default_value(password)
        });
        let email = cx.new(|cx| InputState::new(window, cx).placeholder("you@example.com"));
        // Authenticator apps show 6 digits.
        let code = cx.new(|cx| OtpState::new(6, window, cx));

        // Pressing Enter in any field does what the form's button does.
        let mut _subscriptions: Vec<_> = [&server, &username, &password, &email]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, event, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit(window, cx);
                    }
                })
            })
            .collect();
        // Typing the last digit of the code submits it, no click needed.
        _subscriptions.push(
            cx.subscribe_in(&code, window, |this, _, event, window, cx| {
                if let OtpEvent::Complete = event {
                    this.submit(window, cx);
                }
            }),
        );

        // A field has the cursor from the start, so Enter works at once:
        // the first empty one, or the password if all are filled in (as
        // from the environment), where Enter logs in. Once it's drawn.
        cx.defer_in(window, |this, window, cx| {
            if !this.focus_first_empty(window, cx) {
                this.password
                    .update(cx, |input, cx| input.focus(window, cx));
            }
        });

        let form_bounds = FormBounds::default();
        Self {
            stage: Stage::Form,
            sky: cx.new(|_| NightSky::new(form_bounds.clone())),
            form_bounds,
            server,
            username,
            password,
            email,
            code,
            error: None,
            busy: false,
            _request: None,
            _subscriptions,
        }
    }

    /// Logs in with the last server's saved session, if it still works;
    /// otherwise shows the login form. Meant for app launch.
    pub fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Restoring { quietly: true };
        self.start_request(window, cx, async move |this, cx| {
            // RC_URL, if set, picks the server (handy for the dummy server);
            // otherwise the one used last.
            let chosen = std::env::var("RC_URL")
                .ok()
                .filter(|url| !url.trim().is_empty())
                .map(|url| server_url(&url));
            // The keychain can block (e.g. on a permission prompt): not on the main thread.
            let last = async { SavedSession::last_server() };
            let server = match chosen {
                Some(server) => server,
                None => match cx.background_spawn(last).await {
                    Ok(Some(server)) => server,
                    Ok(None) => {
                        _ = this
                            .update_in(cx, |this, window, cx| this.show_login(None, window, cx));
                        return;
                    }
                    Err(error) => {
                        _ = this.update_in(cx, |this, window, cx| {
                            this.show_login(None, window, cx);
                            this.error =
                                Some(format!("Couldn't read the saved login: {error}").into());
                        });
                        return;
                    }
                },
            };

            // Saved with whose it is: straight in, with what's cached. The
            // workspace's first requests check the session; if the server
            // refuses it, it sends us back here.
            let key = server.clone();
            if let Ok(Some(saved)) = cx
                .background_spawn(async move { SavedSession::load(&key) })
                .await
                && let Some(user) = saved.user.clone()
                && let Ok(client) = Client::new(server.clone())
            {
                log::debug!(
                    "login: opening {server}'s saved session straight away, checked as it loads"
                );
                let session = client.session(saved.credentials());
                // The cache too, while the window is still empty, so the
                // workspace has the stored rooms for its first frame rather
                // than "Loading rooms…".
                let (key, user_id, token) = (
                    server.clone(),
                    session.credentials().user_id.clone(),
                    session.credentials().auth_token.clone(),
                );
                let opened = cx
                    .background_spawn(async move { cache::open(&key, &user_id, &token) })
                    .await;
                let cache = Rc::new(Cache::default());
                match opened {
                    Ok(opened) => cache.set(opened),
                    Err(error) => log::warn!("login: no cache this time: {error}"),
                }
                _ = this.update(cx, |this, cx| {
                    this.logged_in(session, user, None, cache, cx)
                });
                return;
            }

            // No saved user to go in with: the server has to say who we are.
            _ = this.update(cx, |this, cx| {
                this.stage = Stage::Restoring { quietly: false };
                cx.notify();
            });
            match resume(server.clone(), cx).await {
                Ok(Some((session, user))) => {
                    let cache = Rc::new(Cache::default());
                    _ = this.update(cx, |this, cx| {
                        this.logged_in(session, user, None, cache, cx)
                    });
                }
                Ok(None) => {
                    _ = this.update_in(cx, |this, window, cx| {
                        this.show_login(Some(server), window, cx);
                    });
                }
                // E.g. offline: the session may be fine. Let the user retry.
                Err(message) => {
                    _ = this.update(cx, |this, cx| {
                        this.busy = false;
                        this.error = Some(message.into());
                        cx.notify();
                    });
                }
            }
        });
    }

    /// Announces that the user is in; this view's job is done.
    fn logged_in(
        &mut self,
        session: Session,
        user: User,
        notice: Option<SharedString>,
        cache: Rc<Cache>,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        cx.emit(LoggedIn {
            session,
            user,
            notice,
            cache,
        });
    }

    /// Shows the login form, with `server` filled in if given, and the
    /// cursor in the first empty field.
    pub fn show_login(
        &mut self,
        server: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.error = None;
        self.stage = Stage::Form;
        if let Some(server) = server {
            self.server
                .update(cx, |input, cx| input.set_value(server, window, cx));
        }
        let all_filled_in = !self.focus_first_empty(window, cx);
        // For trying things out unattended (the sandbox, a script): with
        // ROCKCHAT_LOG_IN=1 and everything filled in, log in at once, as
        // Enter would. Only here, where launching finds no saved login, so a
        // logout stays logged out.
        if all_filled_in && std::env::var("ROCKCHAT_LOG_IN").as_deref() == Ok("1") {
            log::debug!("login: logging in by itself (ROCKCHAT_LOG_IN)");
            self.submit(window, cx);
        }
        cx.notify();
    }

    /// Puts the cursor in the first empty field of the form; `false` if
    /// they're all filled in.
    fn focus_first_empty(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        for input in [&self.server, &self.username, &self.password] {
            if input.read(cx).value().trim().is_empty() {
                input.update(cx, |input, cx| input.focus(window, cx));
                return true;
            }
        }
        false
    }

    /// The form's main action, for whichever stage we're in.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.stage {
            // Something still empty (Enter in the server field, say): go
            // there instead of logging in.
            Stage::Form if self.focus_first_empty(window, cx) => {}
            Stage::Form | Stage::TwoFactor { .. } => self.log_in(window, cx),
            Stage::ForgotPassword => self.send_reset_link(window, cx),
            Stage::ResetSent { .. } => self.back_to_form(window, cx),
            Stage::Restoring { .. } => {}
        }
    }

    /// Logs in with username and password, plus the 2FA code when in that
    /// stage. From the form, the server is checked first, so that a wrong
    /// address says so rather than "wrong password".
    fn log_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = server_url(&self.server.read(cx).value());
        let (client, code) = match &self.stage {
            Stage::Form => match Client::new(url.clone()) {
                Ok(client) => (client, None),
                Err(_) => return self.show_error(format!("{url} isn't a server address."), cx),
            },
            Stage::TwoFactor { client } => {
                let code = self.code.read(cx).value().to_string();
                (client.clone(), Some(code))
            }
            Stage::Restoring { .. } | Stage::ForgotPassword | Stage::ResetSent { .. } => return,
        };
        let check_server = code.is_none();
        let request = LoginRequest::Password {
            user: self.username.read(cx).value().trim().to_owned(),
            password: self.password.read(cx).value().to_string(),
            code,
        };

        self.start_request(window, cx, async move |this, cx| {
            /// Which step went wrong: they need different messages.
            enum Failed {
                Server(Error),
                Login(Error),
            }
            // `Client` is cheap to clone; one copy goes to tokio, one stays here.
            let api = client.clone();
            let result = tokio_bridge::run(async move {
                if check_server {
                    let info = api.server_info().await.map_err(Failed::Server)?;
                    log::debug!("login: {} is Rocket.Chat {}", api.server(), info.version);
                }
                api.login(&request).await.map_err(Failed::Login)
            })
            .await;

            let login = match result {
                Ok(login) => login,
                Err(failed) => {
                    _ = this.update_in(cx, |this, window, cx| {
                        this.busy = false;
                        match failed {
                            Failed::Server(error) => {
                                this.error = Some(describe_server_error(&url, &error));
                            }
                            Failed::Login(Error::Api(api)) => match api.kind() {
                                ApiErrorKind::TwoFactorRequired(_) => {
                                    log::debug!("login: the server wants a 2FA code");
                                    this.stage = Stage::TwoFactor { client };
                                    this.reset_code(window, cx);
                                }
                                ApiErrorKind::TwoFactorInvalid(_) => {
                                    this.error = Some("Wrong code. Try again.".into());
                                    this.reset_code(window, cx);
                                }
                                _ => this.error = Some(describe_login_error(&Error::Api(api))),
                            },
                            Failed::Login(error) => {
                                this.error = Some(describe_login_error(&error));
                            }
                        }
                        cx.notify();
                    });
                    return;
                }
            };

            // Save for next launch *before* announcing the login: whoever hears
            // `LoggedIn` may drop this view, which would cancel a save still running.
            log::debug!(
                "login: logged in as {}; saving the session",
                login.me.username
            );
            let session = client.session(login.credentials());
            let saved = SavedSession::from_session(&session, &login.me);
            let notice = match cx.background_spawn(async move { saved.save() }).await {
                Ok(()) => None,
                Err(error) => Some(format!("Couldn't save the login for next time: {error}")),
            };
            _ = this.update(cx, |this, cx| {
                // A new login, a new token: its cache is new too, opened by the workspace.
                let cache = Rc::new(Cache::default());
                this.logged_in(session, login.me, notice.map(Into::into), cache, cx);
            });
        });
    }

    /// Empties the 2FA code boxes and puts the cursor in the first one.
    fn reset_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code.update(cx, |code, cx| {
            code.set_value("", window, cx);
            code.focus(window, cx);
        });
    }

    /// Leaves the 2FA stage for the form again, keeping what was typed.
    fn cancel_two_factor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Form;
        self.error = None;
        self.password
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// From the form's "Forgot your password?": asks for the email to send a
    /// reset link to. The server comes from the form, so it's needed first.
    fn forgot_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.server.read(cx).value().trim().is_empty() {
            self.server.update(cx, |input, cx| input.focus(window, cx));
            return self.show_error("Type the server's address first.", cx);
        }
        log::debug!("login: forgot password");
        // Logging in by email? Then that's the address, most likely.
        let username = self.username.read(cx).value().trim().to_owned();
        if self.email.read(cx).value().trim().is_empty() && username.contains('@') {
            self.email
                .update(cx, |input, cx| input.set_value(username, window, cx));
        }
        self.stage = Stage::ForgotPassword;
        self.error = None;
        self.email.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Asks the server to email a reset link. The server is checked first,
    /// as for logging in, and so is whether it allows resets at all, which it
    /// otherwise only says in an English sentence.
    fn send_reset_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let email = self.email.read(cx).value().trim().to_owned();
        if email.is_empty() {
            self.email.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        let url = server_url(&self.server.read(cx).value());
        let Ok(client) = Client::new(url.clone()) else {
            return self.show_error(format!("{url} isn't a server address."), cx);
        };
        self.start_request(window, cx, async move |this, cx| {
            enum Failed {
                Server(Error),
                NotAllowed,
                Reset(Error),
            }
            let to = email.clone();
            let result = tokio_bridge::run(async move {
                client.server_info().await.map_err(Failed::Server)?;
                let settings = client
                    .public_settings(&["Accounts_PasswordReset"])
                    .await
                    .map_err(Failed::Server)?;
                // Missing (an old server, say): try anyway, the server decides.
                if settings
                    .first()
                    .is_some_and(|setting| setting.value == false)
                {
                    return Err(Failed::NotAllowed);
                }
                client.forgot_password(&to).await.map_err(Failed::Reset)
            })
            .await;

            _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        log::debug!("login: {url} took the password reset request");
                        this.stage = Stage::ResetSent { email, server: url };
                    }
                    Err(Failed::Server(error)) => {
                        this.error = Some(describe_server_error(&url, &error));
                    }
                    Err(Failed::NotAllowed) => {
                        log::debug!("login: {url} doesn't allow password resets");
                        this.error = Some(
                            format!(
                                "{} doesn't let you reset your password. Ask its admin to.",
                                host(&url)
                            )
                            .into(),
                        );
                    }
                    Err(Failed::Reset(error)) => {
                        log::debug!("login: password reset failed: {error}");
                        this.error = Some(match &error {
                            Error::Api(api) if api.message.is_empty() => api.error.clone().into(),
                            Error::Api(api) => api.message.clone().into(),
                            Error::Http(_) => "Couldn't reach the server.".into(),
                            _ => error.to_string().into(),
                        });
                    }
                }
                cx.notify();
            });
        });
    }

    /// Back to the login form from the password reset cards.
    fn back_to_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Form;
        self.error = None;
        // All filled in? Then the password is most likely the one to type (anew).
        if !self.focus_first_empty(window, cx) {
            self.password
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Marks the view busy and runs `work` as a task that can update the view and its window.
    fn start_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(WeakEntity<Self>, &mut AsyncWindowContext) + 'static,
    ) {
        self.busy = true;
        self.error = None;
        self._request = Some(cx.spawn_in(window, work));
        cx.notify();
    }

    /// Shows a message under the form; also used by the app, e.g. after a logout.
    pub fn show_error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        cx.notify();
    }
}

/// A typed server address as a URL: `chat.example.com` → `https://chat.example.com`.
fn server_url(typed: &str) -> String {
    let typed = typed.trim().trim_end_matches('/');
    // Let people type just the host name.
    if typed.contains("://") {
        typed.to_owned()
    } else {
        format!("https://{typed}")
    }
}

/// Tries the session saved for `server`, checking it with the server.
///
/// `Ok(None)`: nothing saved, or it no longer works (then it's forgotten).
/// `Err`: couldn't tell, e.g. offline; the saved session is kept.
async fn resume(
    server: String,
    cx: &mut AsyncWindowContext,
) -> Result<Option<(Session, User)>, String> {
    let key = server.clone();
    let saved = match cx
        .background_spawn(async move { SavedSession::load(&key) })
        .await
    {
        Ok(Some(saved)) => saved,
        Ok(None) => return Ok(None),
        Err(error) => return Err(format!("Couldn't read the saved login: {error}")),
    };

    // One cheap authenticated request tells whether the session still works.
    let credentials = saved.credentials();
    let address = server.clone();
    let result = tokio_bridge::run(async move {
        let session = Client::new(address)?.session(credentials);
        let user = session.me().await?;
        Ok::<_, Error>((session, user))
    })
    .await;

    match result {
        Ok((session, user)) => {
            // Keep whose it is too (older saves lack it): next launch opens at once.
            if saved.user.as_ref() != Some(&user) {
                let resaved = SavedSession::from_session(&session, &user);
                if let Err(error) = cx.background_spawn(async move { resaved.save() }).await {
                    log::warn!("login: couldn't update the saved session: {error}");
                }
            }
            Ok(Some((session, user)))
        }
        // Logged out elsewhere, expired, or revoked: forget it.
        Err(error) if error.is_logged_out() => {
            _ = cx
                .background_spawn(async move { SavedSession::delete(&server) })
                .await;
            Ok(None)
        }
        Err(error) => Err(format!("Couldn't sign in: {error}")),
    }
}

/// What went wrong reaching `url` before even logging in.
fn describe_server_error(url: &str, error: &Error) -> SharedString {
    match error {
        Error::Http(_) => format!("Couldn't reach {url}.").into(),
        _ => format!("{url} doesn't look like a Rocket.Chat server.").into(),
    }
}

fn describe_login_error(error: &Error) -> SharedString {
    match error {
        Error::Api(api) => match api.kind() {
            ApiErrorKind::Unauthorized => "Wrong username or password.".into(),
            _ => api.to_string().into(),
        },
        Error::Http(_) => "Couldn't reach the server.".into(),
        _ => error.to_string().into(),
    }
}

impl Render for Login {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Launching with a saved session: nothing to show for the blink it
        // takes, just the window's background (the root view paints it).
        if let Stage::Restoring { quietly: true } = self.stage
            && self.busy
        {
            return div().size_full().into_any_element();
        }

        // `cx.listener` turns a method call on this view into a click handler.
        let submit = cx.listener(|this, _, window, cx| this.submit(window, cx));

        let (heading, content) =
            match &self.stage {
                Stage::Form => (
                    Some("Log in to Rocket.Chat"),
                    v_form()
                        .child(field().label("Server").child(Input::new(&self.server)))
                        .child(
                            field()
                                .label("Username or email")
                                .child(Input::new(&self.username)),
                        )
                        .child(
                            field().label("Password").child(
                                Input::new(&self.password)
                                    .content_type(InputContentType::Password)
                                    .mask_toggle(),
                            ),
                        )
                        .footer(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("log-in")
                                        .primary()
                                        .w_full()
                                        .label("Log in")
                                        .loading(self.busy)
                                        .on_click(submit),
                                )
                                .child(
                                    Button::new("forgot-password")
                                        .link()
                                        .label("Forgot your password?")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.forgot_password(window, cx)
                                        })),
                                ),
                        )
                        .into_any_element(),
                ),

                Stage::ForgotPassword => (
                    Some("Reset your password"),
                    v_form()
                        .child(
                            field()
                                .label("Email")
                                .description(format!(
                                    "Your account's address on {}. It'll get a link to set a new password.",
                                    host(&server_url(&self.server.read(cx).value())),
                                ))
                                .child(Input::new(&self.email)),
                        )
                        .footer(
                            div()
                                .flex()
                                .gap_2()
                                .child(Button::new("cancel-reset").ghost().label("Back").on_click(
                                    cx.listener(|this, _, window, cx| this.back_to_form(window, cx)),
                                ))
                                .child(
                                    Button::new("send-reset")
                                        .primary()
                                        .label("Send link")
                                        .loading(self.busy)
                                        .on_click(submit),
                                ),
                        )
                        .into_any_element(),
                ),

                Stage::ResetSent { email, server } => (
                    Some("Check your email"),
                    v_form()
                        .child(field().child(div().child(format!(
                            "If {email} has an account on {}, a link to set a new password \
                             is on its way. Then log in here with the new one.",
                            host(server),
                        ))))
                        .footer(
                            Button::new("back-to-login")
                                .primary()
                                .w_full()
                                .label("Back to login")
                                .on_click(submit),
                        )
                        .into_any_element(),
                ),

                Stage::TwoFactor { client } => (
                    Some("Two-factor authentication"),
                    v_form()
                        .child(
                            field()
                                .label("Authentication code")
                                .description(format!(
                                    "From your authenticator app, for {} on {}.",
                                    self.username.read(cx).value().trim(),
                                    host(client.server()),
                                ))
                                .child(OtpInput::new(&self.code)),
                        )
                        .footer(
                            div()
                                .flex()
                                .gap_2()
                                .child(Button::new("cancel-2fa").ghost().label("Back").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.cancel_two_factor(window, cx)
                                    }),
                                ))
                                .child(
                                    Button::new("verify")
                                        .primary()
                                        .label("Verify")
                                        .loading(self.busy)
                                        .on_click(submit),
                                ),
                        )
                        .into_any_element(),
                ),

                // While checking: just a message. If the check failed (busy is over),
                // the error shows below, with a way to retry or to log in afresh.
                Stage::Restoring { .. } if self.busy => (
                    None,
                    div()
                        .flex()
                        .justify_center()
                        .child(Label::new("Signing in…"))
                        .into_any_element(),
                ),
                Stage::Restoring { .. } => {
                    (
                        None,
                        div()
                            .flex()
                            .gap_2()
                            .child(Button::new("retry").primary().label("Retry").on_click(
                                cx.listener(|this, _, window, cx| this.restore(window, cx)),
                            ))
                            .child(
                                Button::new("log-in-again")
                                    .ghost()
                                    .label("Log in again")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_login(None, window, cx)
                                    })),
                            )
                            .into_any_element(),
                    )
                }
            };

        // A card, so the form reads on the night sky behind it, in light
        // mode too: the theme's background, a hairline edge, a shadow.
        let theme = cx.theme();
        let card = div()
            .relative()
            .w(px(400.))
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .shadow_xl()
            .children(heading.map(|heading| {
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading)
            }))
            .child(content)
            // `Option` is iterable: no error, no child.
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_color(theme.danger).child(Label::new(error))),
            )
            // Notes where the card is, for the sky's arcs to keep clear of.
            .child(self.form_bounds.tracker());

        // The sky first, so it's painted underneath; the card in the middle.
        div()
            .size_full()
            .relative()
            .child(div().absolute().inset_0().child(self.sky.clone()))
            .child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(card),
            )
            .into_any_element()
    }
}

/// `https://chat.example.com` → `chat.example.com`, for showing.
fn host(server: &str) -> &str {
    server.split_once("://").map_or(server, |(_, rest)| rest)
}
