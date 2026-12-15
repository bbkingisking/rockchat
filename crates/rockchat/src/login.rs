//! The login screen. First the server: its address, checked, and how it
//! lets people in ([`LoginOptions`]), so the next card offers only what
//! works there. Then username and password, then a 2FA code if the server
//! asks for one (it only says so once the password is right, so the code
//! can't be on the same card). Behind it all, the night sky (`night_sky`).
//!
//! A successful login is saved (see `saved_session`) and checked again on the
//! next launch ([`Login::restore`]), so the user only logs in once.
//!
//! Also from the login card, where the server allows them:
//! - "Forgot your password?" asks the server to email a reset link
//!   (`Stage::ForgotPassword`); the new password is set on the server's web
//!   page, then used here.
//! - "Create an account" signs up (`Stage::SignUp`), then logs in, unless the
//!   account must first be approved or its email address confirmed.
//!
//! When the user is in, `Login` emits [`LoggedIn`] and its job is done: whoever
//! listens decides what comes next.

use std::rc::Rc;

use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{
    Input, InputContentType, InputEvent, InputState, OtpEvent, OtpInput, OtpState,
};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme, Disableable as _, Sizable as _};
use gpui_kit::*;
use rocketchat_api::auth::{Credentials, LoginRequest, SignUpRequest};
use rocketchat_api::error::{ApiError, ApiErrorKind};
use rocketchat_api::link::{Link, LinkServer};
use rocketchat_api::server::{
    LoginClient, LoginOptions, LoginService, PasswordPolicy, PasswordRule, SignUp,
};
use rocketchat_api::tls::UntrustedCertificate;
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
    /// Logged in just now, rather than a saved session restored.
    pub fresh: bool,
}

// Declares that `Login` emits `LoggedIn` events, so others can subscribe to it.
impl EventEmitter<LoggedIn> for Login {}

/// The login screen showing, for links (see `links`) to reach.
struct Shown(WeakEntity<Login>, AnyWindowHandle);

impl Global for Shown {}

/// A link came while logged out: its server, on the first card. Not if
/// a login is under way, on whichever server.
pub fn link_for(server: String, cx: &mut App) {
    let Some((login, window)) = cx
        .try_global::<Shown>()
        .and_then(|shown| Some((shown.0.upgrade()?, shown.1)))
    else {
        return;
    };
    _ = window.update(cx, |_, window, cx| {
        window.activate_window();
        login.update(cx, |login, cx| {
            if login.busy || !matches!(login.stage, Stage::Server) {
                return;
            }
            log::debug!("login: a link's server, {server}");
            login
                .server
                .update(cx, |input, cx| input.set_value(server, window, cx));
            login.choose_server(window, cx);
        });
    });
}

/// A login made in the browser, handed back (a `rocketchat://auth` link):
/// taken only while the login screen waits for one, from the same server.
/// Any other could log in as someone else, whoever made the link. `false`
/// if it wasn't taken.
pub fn single_sign_on_done(server: &LinkServer, credentials: Credentials, cx: &mut App) -> bool {
    let Some((login, window)) = cx
        .try_global::<Shown>()
        .and_then(|shown| Some((shown.0.upgrade()?, shown.1)))
    else {
        log::debug!("login: no login screen to take a login from the browser");
        return false;
    };
    window
        .update(cx, |_, window, cx| {
            login.update(cx, |login, cx| {
                let on_card = matches!(login.stage, Stage::SingleSignOn { .. });
                let chosen = login.chosen.as_ref().map(|chosen| chosen.client.server());
                let same_server = chosen.is_some_and(|chosen| server.is(chosen));
                let waiting = on_card && !login.busy && same_server;
                if !waiting {
                    log::debug!(
                        "login: not waiting for a login from the browser (on the card: \
                         {on_card}, busy: {}, server: {chosen:?})",
                        login.busy
                    );
                }
                if waiting {
                    window.activate_window();
                    login.finish_single_sign_on(credentials, window, cx);
                }
                waiting
            })
        })
        .unwrap_or(false)
}

/// The oldest Rocket.Chat rockchat is made for, as (major, minor): where
/// single sign-on can first reach apps. Older servers get a warning on the
/// login card, nothing more: most things may well work.
const MINIMUM_SERVER: (u32, u32) = (8, 7);

/// Where the user is in the login flow.
enum Stage {
    /// On launch: checking whether a saved session still works. `quietly`
    /// while it's only the keychain and the disk, which take a blink: the
    /// window stays empty rather than flash the login card. Once the server
    /// has to be asked, "Signing in…".
    Restoring { quietly: bool },
    /// Asking which server.
    Server,
    /// Asking for username and password, on the chosen server.
    Form,
    /// The password was right; the server wants a 2FA code too.
    TwoFactor,
    /// Asking for the email to send a password reset link to.
    ForgotPassword,
    /// The server took the reset request: check your email.
    ResetSent { email: String },
    /// Making an account, the password following these rules.
    SignUp { policy: PasswordPolicy },
    /// An account was made, but can't log in yet.
    SignedUp { username: String, waiting: Waiting },
    /// Logging in with a single sign-on service in the browser: waiting for
    /// the server's page to hand the login back, as a link.
    SingleSignOn { service: LoginService },
    /// The server's certificate isn't one the system trusts: trust it anyway?
    Untrusted {
        client: Client,
        certificate: UntrustedCertificate,
    },
    /// The server asks for a certificate from us (mutual TLS): pick a file.
    ClientCertificate {
        client: Client,
        /// Whose certificate the server didn't take, if it was given one.
        refused: Option<String>,
        /// A file picked that needs a password, for the password field.
        picked: Option<PickedFile>,
    },
}

/// A certificate file picked, waiting for its password.
struct PickedFile {
    name: String,
    contents: Vec<u8>,
}

/// What a new account waits for before it can log in.
#[derive(Clone, Copy)]
enum Waiting {
    Approval,
    EmailConfirmation,
}

/// A server that answered, and how it lets people in.
struct Chosen {
    client: Client,
    options: LoginOptions,
    /// Its single sign-on services, and whether they can log rockchat in:
    /// only servers that hand the login back to apps (see
    /// `LoginOptions::single_sign_on_reaches_apps`).
    services: Vec<LoginService>,
    single_sign_on: bool,
    /// Its version, when older than [`MINIMUM_SERVER`].
    too_old: Option<String>,
}

/// What the login card says about an invite link waiting for it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InviteNote {
    /// Logging in (or signing up) joins its room.
    Good,
    /// Expired, used up, or never was: dropped.
    Gone,
}

/// The token of an invite link waiting for a login on `server`, if any.
fn waiting_invite(server: &str, cx: &App) -> Option<String> {
    match &cx.try_global::<crate::links::Pending>()?.0 {
        Link::Invite {
            server: linked,
            token,
        } if linked.is(server) => Some(token.clone()),
        _ => None,
    }
}

pub struct Login {
    stage: Stage,
    /// The server, once it answered: set by the first card, for all the rest.
    chosen: Option<Chosen>,
    // Each input's text and cursor live in an entity, so they survive re-renders.
    server: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    /// Where to send a password reset link.
    email: Entity<InputState>,
    /// A client certificate file's password.
    certificate_password: Entity<InputState>,
    /// The 2FA code, one box per digit.
    code: Entity<OtpState>,
    /// The sign-up card's.
    new_account: NewAccount,
    /// The last thing that went wrong, shown under the form.
    error: Option<SharedString>,
    /// A request is in flight: buttons show a spinner, and submitting again does nothing.
    busy: bool,
    /// An invite link waiting for a login on the chosen server (see
    /// `links`), as the server judged it: still good, or not.
    invite: Option<InviteNote>,
    /// The warning about an old server, waved away: not shown again until
    /// another server is chosen.
    old_server_dismissed: bool,
    /// The request in flight. Kept because dropping a `Task` cancels it.
    _request: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    /// The background, and where the card is for its arcs to keep clear of.
    sky: Entity<NightSky>,
    form_bounds: FormBounds,
}

/// The sign-up card's fields.
struct NewAccount {
    name: Entity<InputState>,
    username: Entity<InputState>,
    email: Entity<InputState>,
    password: Entity<InputState>,
    password_again: Entity<InputState>,
    /// For the admin, where new accounts need approval.
    reason: Entity<InputState>,
}

impl NewAccount {
    /// In the order they're shown, for finding the first empty one.
    fn fields(&self) -> [&Entity<InputState>; 6] {
        [
            &self.name,
            &self.username,
            &self.email,
            &self.password,
            &self.password_again,
            &self.reason,
        ]
    }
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
        // A link waiting for a login (see `links`) picks the server.
        let linked = cx
            .try_global::<crate::links::Pending>()
            .and_then(|pending| Some(pending.0.server()?.url()));
        let (server, username, password) = (
            linked.unwrap_or_else(|| env(&["ROCKCHAT_SERVER", "RC_URL"])),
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
        let certificate_password = cx.new(|cx| InputState::new(window, cx).masked(true));
        // Authenticator apps show 6 digits.
        let code = cx.new(|cx| OtpState::new(6, window, cx));
        let new_account = NewAccount {
            name: cx.new(|cx| InputState::new(window, cx)),
            username: cx.new(|cx| InputState::new(window, cx)),
            email: cx.new(|cx| InputState::new(window, cx).placeholder("you@example.com")),
            password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            password_again: cx.new(|cx| InputState::new(window, cx).masked(true)),
            reason: cx.new(|cx| InputState::new(window, cx)),
        };

        // Pressing Enter in any field does what the card's button does.
        let mut _subscriptions: Vec<_> =
            [&server, &username, &password, &email, &certificate_password]
                .into_iter()
                .chain(new_account.fields())
                .map(|input| {
                    cx.subscribe_in(input, window, |this, _, event, window, cx| {
                        if let InputEvent::PressEnter { .. } = event {
                            this.submit(window, cx);
                        }
                    })
                })
                .collect();
        // As the sign-up card is filled in, its password rules tick off and
        // its button comes on.
        for input in new_account.fields() {
            _subscriptions.push(cx.subscribe_in(input, window, |_, _, event, _, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }));
        }
        // Typing the last digit of the code submits it, no click needed.
        _subscriptions.push(
            cx.subscribe_in(&code, window, |this, _, event, window, cx| {
                if let OtpEvent::Complete = event {
                    this.submit(window, cx);
                }
            }),
        );

        // Nothing from the environment: the server used last, if any (after a
        // logout, say), so Enter is all it takes. Read off the main thread:
        // the keychain can block.
        if server.read(cx).value().is_empty() {
            let field = server.clone();
            cx.spawn_in(window, async move |_, cx| {
                let last = cx
                    .background_spawn(async { SavedSession::last_server() })
                    .await;
                if let Ok(Some(last)) = last {
                    _ = field.update_in(cx, |input, window, cx| {
                        // Unless something was typed meanwhile.
                        if input.value().is_empty() {
                            input.set_value(last, window, cx);
                        }
                    });
                }
            })
            .detach();
        }

        // The server field has the cursor from the start, so Enter works at
        // once. Once it's drawn.
        let field = server.clone();
        cx.defer_in(window, move |_, window, cx| {
            field.update(cx, |input, cx| input.focus(window, cx));
        });

        cx.set_global(Shown(cx.entity().downgrade(), window.window_handle()));

        let form_bounds = FormBounds::default();
        Self {
            stage: Stage::Server,
            chosen: None,
            sky: cx.new(|_| NightSky::new(form_bounds.clone())),
            form_bounds,
            server,
            username,
            password,
            email,
            certificate_password,
            code,
            new_account,
            error: None,
            busy: false,
            invite: None,
            old_server_dismissed: false,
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
                && let Ok(client) = crate::trusted_certificates::client(server.clone())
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
                    this.logged_in(session, user, None, cache, false, cx)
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
                        this.logged_in(session, user, None, cache, false, cx)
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
        fresh: bool,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        cx.emit(LoggedIn {
            session,
            user,
            notice,
            cache,
            fresh,
        });
    }

    /// Shows the login screen from its first card, with `server` filled in
    /// if given, and goes on with it at once if there is one.
    pub fn show_login(
        &mut self,
        server: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.error = None;
        self.chosen = None;
        self.stage = Stage::Server;
        if let Some(server) = server {
            self.server
                .update(cx, |input, cx| input.set_value(server, window, cx));
        }
        if self.server.read(cx).value().trim().is_empty() {
            self.server.update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.choose_server(window, cx);
        }
        cx.notify();
    }

    /// Checks the typed server and asks how it lets people in; then the
    /// login card, made for it.
    fn choose_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = server_url(&self.server.read(cx).value());
        let Ok(client) = crate::trusted_certificates::client(url.clone()) else {
            return self.show_error(format!("{url} isn't a server address."), cx);
        };
        let invite = waiting_invite(client.server(), cx);
        self.start_request(window, cx, async move |this, cx| {
            let api = client.clone();
            let result = tokio_bridge::run(async move {
                let info = api.server_info().await?;
                log::debug!("login: {} is Rocket.Chat {}", api.server(), info.version);
                let options = api.login_options().await?;
                // No services, or none readable: the password form only.
                let services = api.login_services().await.unwrap_or_else(|error| {
                    log::debug!("login: no single sign-on services: {error}");
                    Vec::new()
                });
                let single_sign_on = options.single_sign_on_reaches_apps(&info.version);
                let (major, minor) = MINIMUM_SERVER;
                let too_old = (!info.is_at_least(major, minor)).then(|| info.version.clone());
                // A waiting invite: still good? Unsure (the check failed):
                // logging in will tell.
                let invite = match invite {
                    Some(token) => Some(api.check_invite(&token).await.unwrap_or(true)),
                    None => None,
                };
                Ok::<_, rocketchat_api::Error>((options, services, single_sign_on, too_old, invite))
            })
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((options, services, single_sign_on, too_old, invite)) => {
                        if let Some(version) = &too_old {
                            log::debug!(
                                "login: {url} runs {version}, older than rockchat is made for"
                            );
                        }
                        this.old_server_dismissed = false;
                        log::debug!("login: {url} lets people in like so: {options:?}");
                        if !services.is_empty() {
                            log::debug!(
                                "login: single sign-on with {:?}; reaches apps: {single_sign_on}",
                                services.iter().map(|s| &s.service).collect::<Vec<_>>()
                            );
                        }
                        this.invite = invite.map(|good| {
                            log::debug!("login: an invite waits; good: {good}");
                            if good {
                                InviteNote::Good
                            } else {
                                cx.remove_global::<crate::links::Pending>();
                                InviteNote::Gone
                            }
                        });
                        this.chosen = Some(Chosen {
                            client,
                            options,
                            services,
                            single_sign_on,
                            too_old,
                        });
                        this.show_form(window, cx);
                        // For trying things out unattended (the sandbox, a
                        // script): with ROCKCHAT_LOG_IN=1 and everything
                        // filled in, log in at once, as Enter would. Only
                        // here, where launching finds no saved login, so a
                        // logout stays logged out.
                        let all_filled_in = [&this.username, &this.password]
                            .iter()
                            .all(|input| !input.read(cx).value().trim().is_empty());
                        if all_filled_in && std::env::var("ROCKCHAT_LOG_IN").as_deref() == Ok("1") {
                            log::debug!("login: logging in by itself (ROCKCHAT_LOG_IN)");
                            this.submit(window, cx);
                        }
                    }
                    Err(error) => match client.untrusted_certificate() {
                        Some(certificate) => {
                            log::debug!(
                                "login: {url}'s certificate isn't trusted ({}): {}",
                                certificate.reason,
                                certificate.fingerprint
                            );
                            this.stage = Stage::Untrusted {
                                client,
                                certificate,
                            };
                        }
                        None if client.client_certificate_requested() => {
                            let refused = crate::client_certificates::for_server(&url)
                                .map(|identity| identity.subject());
                            log::debug!(
                                "login: {url} asks for a client certificate; refused: {refused:?} ({error})"
                            );
                            this.stage = Stage::ClientCertificate {
                                client,
                                refused,
                                picked: None,
                            };
                        }
                        None => this.error = Some(describe_server_error(&url, &error)),
                    },
                }
                cx.notify();
            });
        });
    }

    /// Back to the first card, for another server.
    fn change_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("login: changing server");
        self.chosen = None;
        self.stage = Stage::Server;
        self.error = None;
        self.server.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// The login card, for the chosen server, with the cursor in the first
    /// empty field, or in the password if both are filled in.
    fn show_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Form;
        self.error = None;
        if !self.focus_first_empty(window, cx) {
            self.password
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Puts the cursor in the first empty field of the login card; `false`
    /// if they're all filled in.
    fn focus_first_empty(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        focus_first_empty([&self.username, &self.password], window, cx)
    }

    /// The card's main action, for whichever stage we're in.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.stage {
            Stage::Server if self.server.read(cx).value().trim().is_empty() => {}
            Stage::Server => self.choose_server(window, cx),
            // Servers that only offer single sign-on have no password form.
            Stage::Form
                if !self
                    .chosen
                    .as_ref()
                    .is_some_and(|c| c.options.password_form) => {}
            // Something still empty: go there instead of logging in.
            Stage::Form if self.focus_first_empty(window, cx) => {}
            Stage::Form | Stage::TwoFactor => self.log_in(window, cx),
            Stage::ForgotPassword => self.send_reset_link(window, cx),
            Stage::SignUp { .. } => self.sign_up(window, cx),
            Stage::ResetSent { .. } | Stage::SignedUp { .. } => self.show_form(window, cx),
            Stage::ClientCertificate {
                picked: Some(_), ..
            } => self.open_certificate_file(window, cx),
            Stage::ClientCertificate { picked: None, .. } => self.pick_certificate_file(window, cx),
            // Trusting a certificate takes a click, not Enter; single
            // sign-on happens in the browser.
            Stage::Restoring { .. } | Stage::Untrusted { .. } | Stage::SingleSignOn { .. } => {}
        }
    }

    /// Trusts the certificate shown, for this server, and goes on with it.
    fn trust_certificate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Stage::Untrusted {
            client,
            certificate,
        } = &self.stage
        else {
            return;
        };
        crate::trusted_certificates::trust(client.server(), &certificate.fingerprint);
        self.stage = Stage::Server;
        self.choose_server(window, cx);
    }

    /// The system's file picker, for a client certificate; then opens it.
    fn pick_certificate_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            log::debug!("login: client certificate file picked: {name}");
            let read = cx
                .background_spawn(async move { std::fs::read(&path) })
                .await;
            _ = this.update_in(cx, |this, window, cx| match read {
                Ok(contents) => {
                    this.try_certificate(PickedFile { name, contents }, None, window, cx)
                }
                Err(error) => this.show_error(format!("Couldn't read {name}: {error}."), cx),
            });
        })
        .detach();
    }

    /// The picked file again, with the password typed in.
    fn open_certificate_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Stage::ClientCertificate { picked, .. } = &mut self.stage else {
            return;
        };
        let Some(file) = picked.take() else {
            return;
        };
        let password = self.certificate_password.read(cx).value().to_string();
        self.try_certificate(file, Some(password), window, cx);
    }

    /// Reads `file` as a client certificate (off the main thread: a .p12's
    /// encryption takes a moment): if it opens, imports it for this server
    /// and connects again with it; if it needs a password, asks for one.
    fn try_certificate(
        &mut self,
        file: PickedFile,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use rocketchat_api::tls::{ClientIdentity, IdentityError};
        self.start_request(window, cx, async move |this, cx| {
            let (file, result) = cx
                .background_spawn(async move {
                    let result = ClientIdentity::read(&file.contents, password.as_deref());
                    (file, result)
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                let Stage::ClientCertificate { client, picked, .. } = &mut this.stage else {
                    return;
                };
                let server = client.server().to_owned();
                let name = file.name.clone();
                match result {
                    Ok(identity) => match crate::client_certificates::import(&server, &identity) {
                        Ok(()) => {
                            this.stage = Stage::Server;
                            this.choose_server(window, cx);
                        }
                        Err(error) => {
                            this.show_error(format!("Couldn't keep {name}: {error}."), cx)
                        }
                    },
                    Err(error @ (IdentityError::NeedsPassword | IdentityError::WrongPassword)) => {
                        log::debug!("login: {name}: {error}");
                        let wrong = matches!(error, IdentityError::WrongPassword);
                        *picked = Some(file);
                        this.error =
                            wrong.then(|| format!("That password doesn't open {name}.").into());
                        this.certificate_password.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                            input.focus(window, cx);
                        });
                    }
                    Err(error) => {
                        log::debug!("login: {name} isn't usable: {error}");
                        this.show_error(format!("{name} can't be used: {error}."), cx);
                    }
                }
                cx.notify();
            });
        });
    }

    /// Opens the browser to log in with `service`; the server's page hands
    /// the login back as a link (see [`single_sign_on_done`]).
    fn start_single_sign_on(&mut self, service: LoginService, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        let url = chosen
            .client
            .single_sign_on_url(&service.service, LoginClient::Desktop);
        log::debug!(
            "login: single sign-on with {} in the browser: {url}",
            service.service
        );
        cx.open_url(&url);
        self.error = None;
        self.stage = Stage::SingleSignOn { service };
        cx.notify();
    }

    /// Logs in with the login the browser handed back.
    fn finish_single_sign_on(
        &mut self,
        credentials: Credentials,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        log::debug!("login: the browser handed back a login; checking it");
        let session = chosen.client.session(credentials);
        self.start_request(window, cx, async move |this, cx| {
            let checking = session.clone();
            match tokio_bridge::run(async move { checking.me().await }).await {
                Ok(me) => enter(this, session, me, cx).await,
                Err(error) => {
                    log::warn!("login: the login from the browser didn't work: {error}");
                    _ = this.update_in(cx, |this, window, cx| {
                        this.busy = false;
                        this.show_form(window, cx);
                        this.error = Some(
                            format!(
                                "The login from the browser didn't work: {}",
                                describe_error(&error)
                            )
                            .into(),
                        );
                    });
                }
            }
        });
    }

    /// Logs in with username and password, plus the 2FA code when in that stage.
    fn log_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        let client = chosen.client.clone();
        let code = match self.stage {
            Stage::TwoFactor => Some(self.code.read(cx).value().to_string()),
            _ => None,
        };
        let request = LoginRequest::Password {
            user: self.username.read(cx).value().trim().to_owned(),
            password: self.password.read(cx).value().to_string(),
            code,
        };

        self.start_request(window, cx, async move |this, cx| {
            // `Client` is cheap to clone; one copy goes to tokio, one stays here.
            let api = client.clone();
            let result = tokio_bridge::run(async move { api.login(&request).await }).await;

            let login = match result {
                Ok(login) => login,
                Err(error) => {
                    _ = this.update_in(cx, |this, window, cx| {
                        this.busy = false;
                        match &error {
                            Error::Api(api) => match api.kind() {
                                ApiErrorKind::TwoFactorRequired(_) => {
                                    log::debug!("login: the server wants a 2FA code");
                                    this.stage = Stage::TwoFactor;
                                    this.reset_code(window, cx);
                                }
                                ApiErrorKind::TwoFactorInvalid(_) => {
                                    this.error = Some("Wrong code. Try again.".into());
                                    this.reset_code(window, cx);
                                }
                                _ => this.error = Some(describe_login_error(&error)),
                            },
                            _ => this.error = Some(describe_login_error(&error)),
                        }
                        cx.notify();
                    });
                    return;
                }
            };

            let session = client.session(login.credentials());
            enter(this, session, login.me, cx).await;
        });
    }

    /// Empties the 2FA code boxes and puts the cursor in the first one.
    fn reset_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code.update(cx, |code, cx| {
            code.set_value("", window, cx);
            code.focus(window, cx);
        });
    }

    /// Leaves the 2FA stage for the login card again, keeping what was typed.
    fn cancel_two_factor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Form;
        self.error = None;
        self.password
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// From "Forgot your password?": asks for the email to send a reset link to.
    fn forgot_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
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

    /// Asks the server to email a reset link.
    fn send_reset_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let email = self.email.read(cx).value().trim().to_owned();
        if email.is_empty() {
            self.email.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        let Some(chosen) = &self.chosen else {
            return;
        };
        let client = chosen.client.clone();
        self.start_request(window, cx, async move |this, cx| {
            let to = email.clone();
            let result = tokio_bridge::run(async move { client.forgot_password(&to).await }).await;
            _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        log::debug!("login: the server took the password reset request");
                        this.stage = Stage::ResetSent { email };
                    }
                    Err(error) => {
                        log::debug!("login: password reset failed: {error}");
                        this.error = Some(describe_error(&error));
                    }
                }
                cx.notify();
            });
        });
    }

    /// From "Create an account": the sign-up card, once the server's
    /// password rules are known.
    fn open_sign_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(chosen) = &self.chosen else {
            return;
        };
        log::debug!("login: signing up");
        let client = chosen.client.clone();
        self.start_request(window, cx, async move |this, cx| {
            let result = tokio_bridge::run(async move { client.password_policy().await }).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                let policy = match result {
                    Ok(policy) => policy,
                    // The server checks anyway; its answer says what's wrong.
                    Err(error) => {
                        log::warn!("login: no password rules, the server will check: {error}");
                        PasswordPolicy::default()
                    }
                };
                log::debug!("login: password rules: {:?}", policy.rules);
                // What was typed on the login card, where it fits.
                let typed = this.username.read(cx).value().trim().to_owned();
                let fields = &this.new_account;
                let target = if typed.contains('@') {
                    &fields.email
                } else {
                    &fields.username
                };
                if target.read(cx).value().is_empty() {
                    target.update(cx, |input, cx| input.set_value(typed, window, cx));
                }
                this.stage = Stage::SignUp { policy };
                this.error = None;
                this.focus_first_empty_new(window, cx);
                cx.notify();
            });
        });
    }

    /// The sign-up card's fields shown for the chosen server.
    fn new_account_fields(&self) -> Vec<&Entity<InputState>> {
        let Some(chosen) = &self.chosen else {
            return Vec::new();
        };
        let fields = &self.new_account;
        let mut shown = vec![
            &fields.name,
            &fields.username,
            &fields.email,
            &fields.password,
        ];
        if chosen.options.confirm_password {
            shown.push(&fields.password_again);
        }
        shown
    }

    /// Puts the cursor in the sign-up card's first empty field that must be
    /// filled in; `false` if there's none.
    fn focus_first_empty_new(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let name_optional = self
            .chosen
            .as_ref()
            .is_some_and(|chosen| !chosen.options.name_required);
        let required = self
            .new_account_fields()
            .into_iter()
            .filter(|field| !(name_optional && *field == &self.new_account.name));
        focus_first_empty(required, window, cx)
    }

    /// What's wrong with the sign-up card as filled in, as far as can be
    /// told here, each with the field to fix; empty when it can be sent.
    /// The Create account button waits for that; Enter lists them.
    fn sign_up_problems(
        &self,
        policy: &PasswordPolicy,
        options: &LoginOptions,
        cx: &App,
    ) -> Vec<(Entity<InputState>, String)> {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let fields = &self.new_account;
        let password = value(&fields.password);
        let email = value(&fields.email).trim().to_owned();
        let mut problems = Vec::new();

        let mut required = vec![
            (&fields.username, "username"),
            (&fields.email, "email"),
            (&fields.password, "password"),
        ];
        if options.name_required {
            required.insert(0, (&fields.name, "name"));
        }
        if options.confirm_password {
            required.push((&fields.password_again, "password again"));
        }
        let missing: Vec<_> = required
            .into_iter()
            .filter(|(field, _)| value(field).trim().is_empty())
            .collect();
        if let Some((field, _)) = missing.first() {
            let names: Vec<&str> = missing.iter().map(|(_, name)| *name).collect();
            problems.push(((*field).clone(), format!("Fill in: {}.", names.join(", "))));
        }
        if !email.is_empty() && !email.contains('@') {
            problems.push((
                fields.email.clone(),
                "The email address is missing its @.".into(),
            ));
        }
        let again = value(&fields.password_again);
        if options.confirm_password && !again.is_empty() && again != password {
            problems.push((
                fields.password_again.clone(),
                "The two passwords differ.".into(),
            ));
        }
        if !password.is_empty() {
            for rule in &policy.rules {
                if rule.is_met(&password) == Some(false) {
                    let text = rule_text(rule);
                    let mut letters = text.chars();
                    let text = letters
                        .next()
                        .map(|first| first.to_lowercase().chain(letters).collect::<String>())
                        .unwrap_or_default();
                    problems.push((
                        fields.password.clone(),
                        format!("The password needs {text}."),
                    ));
                }
            }
        }
        problems
    }

    /// Makes the account, after checking what can be checked here; then
    /// logs in with it, or says what it waits for.
    fn sign_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Stage::SignUp { policy } = &self.stage else {
            return;
        };
        let Some(chosen) = &self.chosen else {
            return;
        };
        let problems = self.sign_up_problems(policy, &chosen.options, cx);
        if let Some((field, _)) = problems.first() {
            log::debug!("login: sign-up form has {} problems", problems.len());
            let field = field.clone();
            let text: Vec<String> = problems.into_iter().map(|(_, text)| text).collect();
            field.update(cx, |input, cx| input.focus(window, cx));
            return self.show_error(text.join("\n"), cx);
        }

        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let fields = &self.new_account;
        let password = value(&fields.password);
        let reason = value(&fields.reason).trim().to_owned();
        let request = SignUpRequest {
            username: value(&fields.username).trim().to_owned(),
            email: value(&fields.email).trim().to_owned(),
            password: password.clone(),
            name: value(&fields.name).trim().to_owned(),
            reason: (chosen.options.manual_approval && !reason.is_empty()).then_some(reason),
        };
        let username = request.username.clone();
        let email_verification = chosen.options.email_verification;
        let client = chosen.client.clone();
        let host = host(client.server()).to_owned();

        self.start_request(window, cx, async move |this, cx| {
            let result = tokio_bridge::run(async move { client.sign_up(&request).await }).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                let account = match result {
                    Ok(account) => account,
                    Err(error) => {
                        log::debug!("login: sign-up refused: {error}");
                        this.error = Some(describe_sign_up_error(&error, &host));
                        return cx.notify();
                    }
                };
                log::debug!(
                    "login: signed up as {} (active: {}, email to confirm: {email_verification})",
                    account.username,
                    account.active,
                );
                // The login card gets the new account, for logging in now or later.
                this.username.update(cx, |input, cx| {
                    input.set_value(username.clone(), window, cx)
                });
                this.password
                    .update(cx, |input, cx| input.set_value(password, window, cx));
                let waiting = if !account.active {
                    Some(Waiting::Approval)
                } else if email_verification {
                    Some(Waiting::EmailConfirmation)
                } else {
                    None
                };
                match waiting {
                    Some(waiting) => {
                        this.stage = Stage::SignedUp { username, waiting };
                        cx.notify();
                    }
                    None => {
                        this.stage = Stage::Form;
                        this.log_in(window, cx);
                    }
                }
            });
        });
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

    /// Shows a message under the card; also used by the app, e.g. after a logout.
    pub fn show_error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        cx.notify();
    }
}

/// Puts the cursor in the first of `fields` that's empty; `false` if none is.
fn focus_first_empty<'a>(
    fields: impl IntoIterator<Item = &'a Entity<InputState>>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    for input in fields {
        if input.read(cx).value().trim().is_empty() {
            input.update(cx, |input, cx| input.focus(window, cx));
            return true;
        }
    }
    false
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
/// After a login: saves the session for next launch, then lets the user in.
/// Saved *before* announcing the login: whoever hears `LoggedIn` may drop
/// the login view, which would cancel a save still running.
async fn enter(this: WeakEntity<Login>, session: Session, me: User, cx: &mut AsyncWindowContext) {
    log::debug!("login: logged in as {}; saving the session", me.username);
    let saved = SavedSession::from_session(&session, &me);
    let notice = match cx.background_spawn(async move { saved.save() }).await {
        Ok(()) => None,
        Err(error) => Some(format!("Couldn't save the login for next time: {error}")),
    };
    _ = this.update(cx, |this, cx| {
        // A new login, a new token: its cache is new too, opened by the workspace.
        let cache = Rc::new(Cache::default());
        this.logged_in(session, me, notice.map(Into::into), cache, true, cx);
    });
}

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
        let session = crate::trusted_certificates::client(address)?.session(credentials);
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

/// The server's own words for what went wrong, without its code: its
/// message, or else its `error`, which is often a sentence ending in one
/// ("… [error-invalid-email]").
fn api_text(api: &ApiError) -> String {
    if !api.message.is_empty() {
        return api.message.clone();
    }
    match api.error.rsplit_once(" [") {
        Some((text, code)) if code.ends_with(']') => text.to_owned(),
        _ => api.error.clone(),
    }
}

fn describe_error(error: &Error) -> SharedString {
    match error {
        Error::Api(api) => api_text(api).into(),
        Error::Http(_) => "Couldn't reach the server.".into(),
        _ => error.to_string().into(),
    }
}

fn describe_login_error(error: &Error) -> SharedString {
    let Error::Api(api) = error else {
        return describe_error(error);
    };
    match (api.kind(), api.code()) {
        (ApiErrorKind::Unauthorized, _) => "Wrong username or password.".into(),
        (_, "error-user-is-not-activated") => {
            "This account is waiting for an admin's approval.".into()
        }
        (_, "error-invalid-email") => {
            "Confirm your email address first, from the email the server sent.".into()
        }
        _ => describe_error(error),
    }
}

fn describe_sign_up_error(error: &Error, host: &str) -> SharedString {
    let Error::Api(api) = error else {
        return describe_error(error);
    };
    match api.code() {
        "error-user-registration-disabled" => format!("{host} doesn't allow sign-ups.").into(),
        "error-user-registration-secret" => {
            format!("{host} only takes sign-ups through its admin's secret link, in a browser.")
                .into()
        }
        "error-invalid-email" => "That isn't an email address the server accepts.".into(),
        "error-invalid-domain" => format!("{host} doesn't take addresses at that domain.").into(),
        // Every rule broken, one per line, in the server's words.
        "error-password-policy-not-met" => {
            let broken: Vec<&str> = api
                .details
                .as_ref()
                .and_then(|details| details.as_array())
                .into_iter()
                .flatten()
                .filter_map(|rule| rule["message"].as_str())
                .collect();
            if broken.is_empty() {
                "The password doesn't follow the server's rules.".into()
            } else {
                broken.join("\n").into()
            }
        }
        _ => describe_error(error),
    }
}

/// A password rule, for the list under the new password.
fn rule_text(rule: &PasswordRule) -> String {
    match rule {
        PasswordRule::MinLength(min) => format!("At least {min} characters"),
        PasswordRule::MaxLength(max) => format!("At most {max} characters"),
        PasswordRule::MaxRepeats(max) => format!("No character more than {max} times in a row"),
        PasswordRule::Lowercase => "A lowercase letter, a to z".into(),
        PasswordRule::Uppercase => "An uppercase letter, A to Z".into(),
        PasswordRule::Number => "A digit".into(),
        PasswordRule::Special => "Something other than a letter a to z or a digit".into(),
        PasswordRule::Unknown(name) => format!("The server's rule \"{name}\""),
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
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let host = self
            .chosen
            .as_ref()
            .map(|chosen| host(chosen.client.server()).to_owned())
            .unwrap_or_default();
        // Under a card's heading: which server, and a way to pick another.
        let on_server = |prefix: &str, cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(format!("{prefix} {host}"))
                .child(
                    Button::new("change-server")
                        .link()
                        .label("Change")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.change_server(window, cx)),
                        ),
                )
        };
        // A Back and a main button, side by side.
        let back_and = |id: &'static str,
                        label: &'static str,
                        busy: bool,
                        ready: bool,
                        cx: &mut Context<Self>| {
            div()
                .flex()
                .gap_2()
                .child(
                    Button::new("back")
                        .ghost()
                        .label("Back")
                        .on_click(cx.listener(|this, _, window, cx| this.show_form(window, cx))),
                )
                .child(
                    Button::new(id)
                        .primary()
                        .label(label)
                        .loading(busy)
                        .disabled(!ready)
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                )
        };

        let (heading, subheading, content): (Option<SharedString>, Option<AnyElement>, AnyElement) =
            match &self.stage {
                Stage::Server => (
                    Some("Log in to Rocket.Chat".into()),
                    None,
                    v_form()
                        .child(field().label("Server").child(Input::new(&self.server)))
                        .footer(
                            Button::new("continue")
                                .primary()
                                .w_full()
                                .label("Continue")
                                .loading(self.busy)
                                .on_click(submit),
                        )
                        .into_any_element(),
                ),

                Stage::Form => {
                    let options = self.chosen.as_ref().map(|chosen| &chosen.options);
                    // Single sign-on: a button per service, in the server's
                    // colors; or, where its sign-on can't reach apps, why not.
                    let services = self
                        .chosen
                        .as_ref()
                        .map(|chosen| (chosen.services.clone(), chosen.single_sign_on))
                        .unwrap_or_default();
                    let single_sign_on = match services {
                        (services, _) if services.is_empty() => None,
                        (services, true) => Some(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .children(services.into_iter().enumerate().map(|(i, service)| {
                                    let label = service.label.clone();
                                    service_button(i, &service, cx)
                                        .w_full()
                                        .label(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_single_sign_on(service.clone(), cx)
                                        }))
                                }))
                                .into_any_element(),
                        ),
                        (services, false) => Some(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child(format!(
                                    "{host} also offers single sign-on ({}), which needs a newer \
                                     Rocket.Chat to reach apps: 8.7 with the modern OAuth flow \
                                     on, or 9.0.",
                                    services
                                        .iter()
                                        .map(|service| service.label.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ))
                                .into_any_element(),
                        ),
                    };
                    let password_form = options.is_some_and(|options| options.password_form);
                    let content = if password_form {
                        let mut links = div().w_full().flex().flex_col().items_center().gap_1();
                        if options.is_some_and(|options| options.password_reset) {
                            links = links.child(
                                Button::new("forgot-password")
                                    .link()
                                    .label("Forgot your password?")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.forgot_password(window, cx)
                                    })),
                            );
                        }
                        match options.map(|options| options.sign_up) {
                            Some(SignUp::Open) => {
                                links = links.child(
                                    Button::new("sign-up")
                                        .link()
                                        .label("Create an account")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_sign_up(window, cx)
                                        })),
                                );
                            }
                            Some(SignUp::SecretLink) => {
                                links = links.child(
                                    div()
                                        .text_sm()
                                        .text_color(muted)
                                        .child("New accounts: through the admin's link, in a browser."),
                                );
                            }
                            Some(SignUp::Off) | None => {}
                        }
                        v_form()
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
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        Button::new("log-in")
                                            .primary()
                                            .w_full()
                                            .label("Log in")
                                            .loading(self.busy)
                                            .on_click(submit),
                                    )
                                    .child(links),
                            )
                            .into_any_element()
                    } else if single_sign_on.is_none() {
                        div()
                            .child(format!("{host} offers no way to log in that rockchat can use."))
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    };
                    let content = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(content)
                        .children(single_sign_on)
                        .into_any_element();
                    let invite = self.invite.map(|note| {
                        let (text, color) = match note {
                            InviteNote::Good => (
                                "You're invited to a room here: log in or create an account to join it.",
                                muted,
                            ),
                            InviteNote::Gone => (
                                "That invite has expired or been used up; ask for a new one.",
                                theme.danger,
                            ),
                        };
                        div().text_sm().text_color(color).child(text)
                    });
                    // An old server: said once, and waved away with ×.
                    let too_old = self
                        .chosen
                        .as_ref()
                        .and_then(|chosen| chosen.too_old.clone())
                        .filter(|_| !self.old_server_dismissed)
                        .map(|version| {
                            let (major, minor) = MINIMUM_SERVER;
                            Alert::warning(
                                "old-server",
                                format!(
                                    "Rocket.Chat {version}: rockchat is made for {major}.{minor} \
                                     and newer, so some things may not work."
                                ),
                            )
                            .small()
                            .on_close(cx.listener(|this, _, _, cx| {
                                log::debug!("login: old-server warning dismissed");
                                this.old_server_dismissed = true;
                                cx.notify();
                            }))
                        });
                    (
                        Some("Log in".into()),
                        Some(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(on_server("to", cx))
                                .children(too_old)
                                .children(invite)
                                .into_any_element(),
                        ),
                        content,
                    )
                }

                Stage::TwoFactor => (
                    Some("Two-factor authentication".into()),
                    None,
                    v_form()
                        .child(
                            field()
                                .label("Authentication code")
                                .description(format!(
                                    "From your authenticator app, for {} on {host}.",
                                    self.username.read(cx).value().trim(),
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

                Stage::ForgotPassword => (
                    Some("Reset your password".into()),
                    None,
                    v_form()
                        .child(
                            field()
                                .label("Email")
                                .description(format!(
                                    "Your account's address on {host}. It'll get a link to set a new password."
                                ))
                                .child(Input::new(&self.email)),
                        )
                        .footer(back_and("send-reset", "Send link", self.busy, true, cx))
                        .into_any_element(),
                ),

                Stage::Untrusted {
                    client,
                    certificate,
                } => {
                    let server = self::host(client.server()).to_owned();
                    (
                        Some("Untrusted certificate".into()),
                        None,
                        v_form()
                            .child(field().child(div().child(format!(
                                "{server}'s certificate isn't one this system trusts: {}.",
                                certificate.reason
                            ))))
                            .child(
                                field().label("Its SHA-256 fingerprint").child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_sm()
                                        .child(certificate.fingerprint.to_string()),
                                ),
                            )
                            .child(field().child(div().text_sm().text_color(muted).child(
                                "Trust it only if you know it's the server's.",
                            )))
                            .footer(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(Button::new("back").ghost().label("Back").on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.change_server(window, cx)
                                        }),
                                    ))
                                    .child(
                                        Button::new("trust")
                                            .danger()
                                            .label("Trust this certificate")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.trust_certificate(window, cx)
                                            })),
                                    ),
                            )
                            .into_any_element(),
                    )
                }

                Stage::ClientCertificate {
                    client,
                    refused,
                    picked,
                } => {
                    let server = self::host(client.server()).to_owned();
                    let why = match refused {
                        Some(subject) if !subject.is_empty() => format!(
                            "{server} didn't accept the certificate for {subject}. Choose another."
                        ),
                        Some(_) => format!("{server} didn't accept the certificate. Choose another."),
                        None => format!(
                            "{server} asks for a certificate from you before it lets anyone in: \
                             a file you were given for it, PEM or .p12."
                        ),
                    };
                    let mut form = v_form().child(field().child(div().child(why)));
                    let (id, label): (&str, &str) = match picked {
                        Some(file) => {
                            form = form.child(
                                field()
                                    .label(format!("Password for {}", file.name))
                                    .child(Input::new(&self.certificate_password)),
                            );
                            ("open-certificate", "Open")
                        }
                        None => ("pick-certificate", "Choose a file…"),
                    };
                    (
                        Some("Client certificate".into()),
                        None,
                        form.child(field().child(div().text_sm().text_color(muted).child(
                            "rockchat keeps a copy for this server, readable only by you.",
                        )))
                        .footer(
                            div()
                                .flex()
                                .gap_2()
                                .child(Button::new("back").ghost().label("Back").on_click(
                                    cx.listener(|this, _, window, cx| this.change_server(window, cx)),
                                ))
                                .child(
                                    Button::new(id)
                                        .primary()
                                        .label(label)
                                        .loading(self.busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit(window, cx)
                                        })),
                                ),
                        )
                        .into_any_element(),
                    )
                }

                Stage::SingleSignOn { service } => {
                    let service = service.clone();
                    (
                        Some("Continue in your browser".into()),
                        None,
                        v_form()
                            .child(field().child(div().child(format!(
                                "Log in with {} in the browser window that opened; rockchat \
                                 continues once it's done.",
                                service.label
                            ))))
                            .footer(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        Button::new("back")
                                            .ghost()
                                            .label("Back")
                                            .loading(self.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                log::debug!("login: single sign-on given up");
                                                this.show_form(window, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("open-again")
                                            .outline()
                                            .label("Open it again")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.start_single_sign_on(service.clone(), cx)
                                            })),
                                    ),
                            )
                            .into_any_element(),
                    )
                }

                Stage::ResetSent { email } => (
                    Some("Check your email".into()),
                    None,
                    v_form()
                        .child(field().child(div().child(format!(
                            "If {email} has an account on {host}, a link to set a new password \
                             is on its way. Then log in here with the new one."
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

                Stage::SignUp { policy } => {
                    let options = self.chosen.as_ref().map(|chosen| &chosen.options);
                    let name_required = options.is_none_or(|options| options.name_required);
                    let fields = &self.new_account;
                    let confirm = options.is_some_and(|options| options.confirm_password);
                    let ready = options.is_some_and(|options| {
                        self.sign_up_problems(policy, options, cx).is_empty()
                    });
                    let password = fields.password.read(cx).value().to_string();
                    let again = fields.password_again.read(cx).value().to_string();
                    // The server's rules, then ours: the two passwords match.
                    let mut checks: Vec<(Option<bool>, String)> = policy
                        .rules
                        .iter()
                        .map(|rule| (rule.is_met(&password), rule_text(rule)))
                        .collect();
                    if confirm {
                        checks.push((
                            Some(!again.is_empty() && again == password),
                            "Both passwords match".into(),
                        ));
                    }
                    let rules = div().flex().flex_col().text_sm().children(
                        checks.into_iter().map(|(met, text)| {
                            let (mark, color) = match met {
                                Some(true) => ("✓", theme.success),
                                Some(false) => ("•", muted),
                                None => ("?", muted),
                            };
                            div()
                                .flex()
                                .gap_2()
                                .text_color(color)
                                .child(mark)
                                .child(text)
                        }),
                    );
                    // Under the last password field.
                    let with_rules = |input: &Entity<InputState>, rules: Div| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                Input::new(input)
                                    .content_type(InputContentType::Password)
                                    .mask_toggle(),
                            )
                            .child(rules)
                    };
                    let mut form = v_form()
                        .child(
                            field()
                                .label(if name_required { "Name" } else { "Name (optional)" })
                                .child(Input::new(&fields.name)),
                        )
                        .child(field().label("Username").child(Input::new(&fields.username)))
                        .child(field().label("Email").child(Input::new(&fields.email)))
                        ;
                    form = if confirm {
                        form.child(
                            field().label("Password").child(
                                Input::new(&fields.password)
                                    .content_type(InputContentType::Password)
                                    .mask_toggle(),
                            ),
                        )
                        .child(
                            field()
                                .label("Password again")
                                .child(with_rules(&fields.password_again, rules)),
                        )
                    } else {
                        form.child(
                            field()
                                .label("Password")
                                .child(with_rules(&fields.password, rules)),
                        )
                    };
                    if options.is_some_and(|options| options.manual_approval) {
                        form = form.child(
                            field()
                                .label("Why you'd like an account (optional)")
                                .description("For the admin, who approves new accounts.")
                                .child(Input::new(&fields.reason)),
                        );
                    }
                    (
                        Some("Create an account".into()),
                        Some(on_server("on", cx).into_any_element()),
                        form.footer(back_and("create-account", "Create account", self.busy, ready, cx))
                            .into_any_element(),
                    )
                }

                Stage::SignedUp { username, waiting } => {
                    let text = match waiting {
                        Waiting::Approval => format!(
                            "@{username} is waiting for an admin of {host} to approve it. \
                             You can log in once they have."
                        ),
                        Waiting::EmailConfirmation => format!(
                            "Confirm your email address from the email {host} sent, \
                             then log in as @{username}."
                        ),
                    };
                    (
                        Some("Account made".into()),
                        None,
                        v_form()
                            .child(field().child(div().child(text)))
                            .footer(
                                Button::new("back-to-login")
                                    .primary()
                                    .w_full()
                                    .label("Back to login")
                                    .on_click(submit),
                            )
                            .into_any_element(),
                    )
                }

                // While checking: just a message. If the check failed (busy is over),
                // the error shows below, with a way to retry or to log in afresh.
                Stage::Restoring { .. } if self.busy => (
                    None,
                    None,
                    div()
                        .flex()
                        .justify_center()
                        .child(Label::new("Signing in…"))
                        .into_any_element(),
                ),
                Stage::Restoring { .. } => (
                    None,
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
                ),
            };

        // A card, so the form reads on the night sky behind it, in light
        // mode too: the theme's background, a hairline edge, a shadow.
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
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .children(subheading)
            }))
            .child(content)
            // `Option` is iterable: no error, no child.
            .children(
                self.error
                    .clone()
                    // Not `Label`, which sets its own color. A line per problem.
                    .map(|error| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_color(theme.danger)
                            .children(error.split('\n').map(|line| div().child(line.to_owned())))
                    }),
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
/// A single sign-on service's button, in the colors its admin chose, where
/// they read as colors: tinted at rest, solid under the pointer.
fn service_button(index: usize, service: &LoginService, cx: &App) -> Button {
    let color = |css: &Option<String>| {
        css.as_deref()
            .and_then(|css| Rgba::try_from(css).ok())
            .map(Hsla::from)
    };
    let button = Button::new(("single-sign-on", index));
    match (color(&service.button_color), color(&service.label_color)) {
        (Some(background), foreground) => button.custom(
            ButtonCustomVariant::new(cx)
                .color(background)
                .foreground(foreground.unwrap_or(cx.theme().foreground))
                .hover(background)
                .active(background.opacity(0.85)),
        ),
        _ => button.outline(),
    }
}

pub(crate) fn host(server: &str) -> &str {
    server.split_once("://").map_or(server, |(_, rest)| rest)
}
