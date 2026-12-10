//! The login screen: pick a server, log in with username and password,
//! then enter a 2FA code if the server asks for one.
//!
//! A successful login is saved (see `saved_session`) and checked again on the
//! next launch ([`Login::restore`]), so the user only logs in once.
//!
//! When the user is in, `Login` emits [`LoggedIn`] and its job is done: whoever
//! listens decides what comes next.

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

use crate::saved_session::SavedSession;
use crate::tokio_bridge;

/// Emitted once the user is in, by logging in or by restoring a saved session.
pub struct LoggedIn {
    pub session: Session,
    pub user: User,
    /// Something worth telling the user, though not stopping them (e.g. the
    /// login couldn't be saved for next time).
    pub notice: Option<SharedString>,
}

// Declares that `Login` emits `LoggedIn` events, so others can subscribe to it.
impl EventEmitter<LoggedIn> for Login {}

/// Where the user is in the login flow.
enum Stage {
    /// On launch: checking whether a saved session still works.
    Restoring,
    /// Asking for the server's address.
    Server,
    /// The server checked out; asking for username and password.
    Credentials {
        client: Client,
        version: SharedString,
    },
    /// The password was right; the server wants a 2FA code too.
    TwoFactor {
        client: Client,
        version: SharedString,
    },
}

pub struct Login {
    stage: Stage,
    // Each input's text and cursor live in an entity, so they survive re-renders.
    server: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    /// The 2FA code, one box per digit.
    code: Entity<OtpState>,
    /// The last thing that went wrong, shown under the form.
    error: Option<SharedString>,
    /// A request is in flight: buttons show a spinner, and submitting again does nothing.
    busy: bool,
    /// The request in flight. Kept because dropping a `Task` cancels it.
    _request: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Login {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let server = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("chat.example.com")
                .default_value(std::env::var("RC_URL").unwrap_or_default())
        });
        let username = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        // Authenticator apps show 6 digits.
        let code = cx.new(|cx| OtpState::new(6, window, cx));

        // Pressing Enter in any field does what the form's button does.
        let mut _subscriptions: Vec<_> = [&server, &username, &password]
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

        Self {
            stage: Stage::Server,
            server,
            username,
            password,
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
        self.stage = Stage::Restoring;
        self.start_request(window, cx, async move |this, cx| {
            // RC_URL, if set, picks the server (handy for the fake server);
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
                _ = this.update(cx, |this, cx| this.logged_in(session, user, None, cx));
                return;
            }

            match resume(server.clone(), cx).await {
                Ok(Some((session, user))) => {
                    _ = this.update(cx, |this, cx| this.logged_in(session, user, None, cx));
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
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        cx.emit(LoggedIn {
            session,
            user,
            notice,
        });
    }

    /// Shows the login form from its first stage, with `server` filled in if given.
    fn show_login(&mut self, server: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = None;
        self.stage = Stage::Server;
        if let Some(server) = server {
            self.server
                .update(cx, |input, cx| input.set_value(server, window, cx));
        }
        cx.notify();
    }

    /// The form's main action, for whichever stage we're in.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.stage {
            Stage::Server => self.check_server(window, cx),
            Stage::Credentials { .. } | Stage::TwoFactor { .. } => self.log_in(window, cx),
            Stage::Restoring => {}
        }
    }

    fn check_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.server.read(cx).value().trim().to_owned();
        if typed.is_empty() {
            return self.show_error("Enter the server's address.", cx);
        }
        let url = server_url(&typed);

        self.start_request(window, cx, async move |this, cx| {
            let address = url.clone();
            let result = tokio_bridge::run(async move {
                let client = Client::new(address)?;
                let info = client.server_info().await?;
                Ok::<_, Error>((client, info))
            })
            .await;

            // A session saved for this server? Then no need to log in.
            let mut problem = None;
            if let Ok((client, _)) = &result {
                match resume(client.server().to_owned(), cx).await {
                    Ok(Some((session, user))) => {
                        // Chosen here: the one to open next time too (a fresh
                        // login notes it when saving; resuming must say so).
                        let server = client.server().to_owned();
                        log::debug!("login: resumed the saved session for {server}; it's the last server now");
                        if let Err(error) = cx
                            .background_spawn(async move { SavedSession::remember_last(&server) })
                            .await
                        {
                            log::warn!("login: couldn't note the last server: {error}");
                        }
                        _ = this.update(cx, |this, cx| this.logged_in(session, user, None, cx));
                        return;
                    }
                    Ok(None) => {}
                    // Odd, as the server just answered; log in normally, but say so.
                    Err(message) => problem = Some(message),
                }
            }

            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((client, info)) => {
                        this.stage = Stage::Credentials {
                            client,
                            version: info.version.into(),
                        };
                        this.error = problem.map(Into::into);
                        this.username
                            .update(cx, |input, cx| input.focus(window, cx));
                    }
                    Err(Error::Http(_)) => {
                        this.error = Some(format!("Couldn't reach {url}.").into());
                    }
                    Err(_) => {
                        this.error =
                            Some(format!("{url} doesn't look like a Rocket.Chat server.").into());
                    }
                }
                cx.notify();
            });
        });
    }

    /// Logs in with username and password, plus the 2FA code when in that stage.
    fn log_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (client, version, code) = match &self.stage {
            Stage::Credentials { client, version } => (client.clone(), version.clone(), None),
            Stage::TwoFactor { client, version } => {
                let code = self.code.read(cx).value().to_string();
                (client.clone(), version.clone(), Some(code))
            }
            _ => return,
        };
        let request = LoginRequest::Password {
            user: self.username.read(cx).value().trim().to_owned(),
            password: self.password.read(cx).value().to_string(),
            code,
        };

        self.start_request(window, cx, async move |this, cx| {
            // `Client` is cheap to clone; one copy goes to tokio, one stays for the stage.
            let api = client.clone();
            let result = tokio_bridge::run(async move { api.login(&request).await }).await;

            let login = match result {
                Ok(login) => login,
                Err(error) => {
                    _ = this.update_in(cx, |this, window, cx| {
                        this.busy = false;
                        match error {
                            Error::Api(api) => match api.kind() {
                                ApiErrorKind::TwoFactorRequired(_) => {
                                    this.stage = Stage::TwoFactor { client, version };
                                    this.reset_code(window, cx);
                                }
                                ApiErrorKind::TwoFactorInvalid(_) => {
                                    this.error = Some("Wrong code. Try again.".into());
                                    this.reset_code(window, cx);
                                }
                                _ => this.error = Some(describe_login_error(&Error::Api(api))),
                            },
                            error => this.error = Some(describe_login_error(&error)),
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
                this.logged_in(session, login.me, notice.map(Into::into), cx);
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

    /// Goes back to the server stage, keeping what was typed.
    fn change_server(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Server;
        self.error = None;
        cx.notify();
    }

    /// Leaves the 2FA stage for the username and password again.
    fn cancel_two_factor(&mut self, cx: &mut Context<Self>) {
        if let Stage::TwoFactor { client, version } = &self.stage {
            self.stage = Stage::Credentials {
                client: client.clone(),
                version: version.clone(),
            };
            self.error = None;
            cx.notify();
        }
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
        // `cx.listener` turns a method call on this view into a click handler.
        let submit = cx.listener(|this, _, window, cx| this.submit(window, cx));

        let content = match &self.stage {
            Stage::Server => v_form()
                .child(field().label("Server").child(Input::new(&self.server)))
                .footer(
                    Button::new("continue")
                        .primary()
                        .label("Continue")
                        .loading(self.busy)
                        .on_click(submit),
                )
                .into_any_element(),

            Stage::Credentials { version, .. } => v_form()
                .child(
                    field()
                        .label("Server")
                        .description(format!("Rocket.Chat {version}"))
                        .child(
                            Button::new("change-server")
                                .ghost()
                                .label(self.server.read(cx).value())
                                .on_click(cx.listener(|this, _, _, cx| this.change_server(cx))),
                        ),
                )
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
                    Button::new("log-in")
                        .primary()
                        .label("Log in")
                        .loading(self.busy)
                        .on_click(submit),
                )
                .into_any_element(),

            Stage::TwoFactor { .. } => v_form()
                .child(
                    field()
                        .label("Authentication code")
                        .description("From your authenticator app.")
                        .child(OtpInput::new(&self.code)),
                )
                .footer(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            Button::new("cancel-2fa")
                                .ghost()
                                .label("Back")
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_two_factor(cx))),
                        )
                        .child(
                            Button::new("verify")
                                .primary()
                                .label("Verify")
                                .loading(self.busy)
                                .on_click(submit),
                        ),
                )
                .into_any_element(),

            // While checking: just a message. If the check failed (busy is over),
            // the error shows below, with a way to retry or to log in afresh.
            Stage::Restoring if self.busy => div()
                .flex()
                .justify_center()
                .child(Label::new("Signing in…"))
                .into_any_element(),
            Stage::Restoring => div()
                .flex()
                .gap_2()
                .child(
                    Button::new("retry")
                        .primary()
                        .label("Retry")
                        .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
                )
                .child(
                    Button::new("log-in-again")
                        .ghost()
                        .label("Log in again")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.show_login(None, window, cx)),
                        ),
                )
                .into_any_element(),
        };

        div()
            .w(px(360.))
            .flex()
            .flex_col()
            .gap_4()
            .child(content)
            // `Option` is iterable: no error, no child.
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_color(cx.theme().danger).child(Label::new(error))),
            )
    }
}
