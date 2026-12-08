//! The login screen: pick a server, log in with username and password,
//! then enter a 2FA code if the server asks for one.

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
use rocketchat_api::{Client, Error};

use crate::tokio_bridge;

/// Where the user is in the login flow.
enum Stage {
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
    /// Done.
    LoggedIn { username: SharedString },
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

    /// The form's main action, for whichever stage we're in.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.stage {
            Stage::Server => self.check_server(window, cx),
            Stage::Credentials { .. } | Stage::TwoFactor { .. } => self.log_in(window, cx),
            Stage::LoggedIn { .. } => {}
        }
    }

    fn check_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut url = self.server.read(cx).value().trim().to_owned();
        if url.is_empty() {
            return self.show_error("Enter the server's address.", cx);
        }
        // Let people type just the host name.
        if !url.contains("://") {
            url = format!("https://{url}");
        }

        self.start_request(window, cx, async move |this, cx| {
            let address = url.clone();
            let result = tokio_bridge::run(async move {
                let client = Client::new(address)?;
                let info = client.server_info().await?;
                Ok::<_, Error>((client, info))
            })
            .await;

            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((client, info)) => {
                        this.stage = Stage::Credentials {
                            client,
                            version: info.version.into(),
                        };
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

            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(login) => {
                        this.stage = Stage::LoggedIn {
                            username: login.me.username.into(),
                        };
                    }
                    Err(Error::Api(api)) => match api.kind() {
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
                    Err(error) => this.error = Some(describe_login_error(&error)),
                }
                cx.notify();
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

    fn show_error(&mut self, message: &str, cx: &mut Context<Self>) {
        self.error = Some(message.to_owned().into());
        cx.notify();
    }
}

fn describe_login_error(error: &Error) -> SharedString {
    match error {
        Error::Api(api) => match api.kind() {
            ApiErrorKind::Unauthorized => "Wrong username or password.".into(),
            _ => api.to_string().into(),
        },
        Error::Http(_) => "Couldn't reach the server.".into(),
        Error::UnexpectedResponse { .. } => error.to_string().into(),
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

            Stage::LoggedIn { username } => {
                Label::new(format!("Logged in as @{username}")).into_any_element()
            }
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
