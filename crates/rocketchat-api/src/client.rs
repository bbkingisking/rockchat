//! Talking to a Rocket.Chat server over HTTP.
//!
//! - [`Client`]: not logged in; can only make requests that need no credentials, like `login`.
//! - [`Session`]: a `Client` plus [`Credentials`]; every request it makes is authenticated.
//!
//! Keeping them separate means an authenticated call without credentials can't compile.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use reqwest::{RequestBuilder, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::attachment::{Download, FileMessage, UploadResponse, Uploaded};
use crate::auth::{
    AppTwoFactorSetup, Credentials, LoginData, LoginRequest, LoginResponse, SignUpRequest,
    SignUpResponse, SignedUp, TwoFactorCode,
};
use crate::avatar::{self, Avatar, AvatarOf};
use crate::directory::{DirectoryChannel, DirectoryResponse, DirectoryUser};
use crate::error::{ApiError, Error};
use crate::markup::{CustomEmoji, CustomEmojiResponse};
use crate::message::{
    HistoryResponse, Message, MessageChanges, MessageResponse, SyncResponse, ThreadPage,
    ThreadResponse,
};
use crate::room::{
    DirectRoomResponse, InvitedRoom, Room, RoomKind, RoomsResponse, Subscription,
    SubscriptionsResponse, UseInviteResponse, ValidateInviteResponse,
};
use crate::server::{
    AccountOptions, LoginClient, LoginOptions, LoginService, LoginServicesResponse, PasswordPolicy,
    PasswordPolicyResponse, PublicSetting, PublicSettingsResponse, ServerInfo,
};
use crate::tls::{ClientIdentity, Fingerprint, Tls, UntrustedCertificate};
use crate::user::{
    Presence, PresenceResponse, Profile, ProfileChanges, RawProfile, User, UserStatus,
};

/// A connection to one Rocket.Chat server.
///
/// Cheap to clone: clones share the same connection pool.
#[derive(Debug, Clone)]
pub struct Client {
    /// For the API: follows redirects only within the server, as requests
    /// carry the login in headers that a redirect elsewhere would pass on.
    http: reqwest::Client,
    /// For files (avatars, uploads), which may redirect to storage elsewhere
    /// (e.g. S3). Their login is a cookie, which reqwest drops when leaving
    /// the server.
    files: reqwest::Client,
    /// e.g. `https://chat.example.com`, without a trailing slash.
    server: String,
    /// The TLS both connections use, and the certificate last refused.
    tls: Arc<Tls>,
}

impl Client {
    /// `server` is the base URL, e.g. `https://chat.example.com`. Its
    /// certificate must be one the system trusts.
    pub fn new(server: impl Into<String>) -> Result<Self, Error> {
        Self::trusting(server, None)
    }

    /// Like [`Client::new`], but the server may also present the certificate
    /// with fingerprint `trusted`, even one the system doesn't trust (e.g.
    /// self-signed): that one only, as the user agreed to when shown it (see
    /// [`Client::untrusted_certificate`]).
    pub fn trusting(
        server: impl Into<String>,
        trusted: Option<Fingerprint>,
    ) -> Result<Self, Error> {
        Self::with_certificates(server, trusted, None)
    }

    /// Like [`Client::trusting`], presenting `identity` to a server that
    /// asks for a client certificate (mutual TLS). Whether it asked: see
    /// [`Client::client_certificate_requested`].
    pub fn with_certificates(
        server: impl Into<String>,
        trusted: Option<Fingerprint>,
        identity: Option<&ClientIdentity>,
    ) -> Result<Self, Error> {
        let tls = Arc::new(Tls::new(trusted, identity)?);
        let builder = || {
            reqwest::Client::builder()
                .use_preconfigured_tls(tls.rest.clone())
                // A stable User-Agent matters: the server trusts a device for a while after
                // a 2FA check, recognizing it partly by this header.
                .user_agent(concat!("rocketchat-api/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(REQUEST_TIMEOUT)
        };
        let http = builder().redirect(same_server_redirects()).build()?;
        let files = builder().build()?;
        let server = server.into().trim_end_matches('/').to_owned();
        Ok(Self {
            http,
            files,
            server,
            tls,
        })
    }

    /// The server's certificate, if the last connection failed because the
    /// system doesn't trust it (and it isn't the one trusted): to show the
    /// user, who may choose to trust it (see [`Client::trusting`]).
    pub fn untrusted_certificate(&self) -> Option<UntrustedCertificate> {
        self.tls.rejected.lock().ok()?.clone()
    }

    /// Whether the server asked for a client certificate, on any connection
    /// so far. With none given, it then usually refuses the connection: a
    /// TLS error, or an HTTP error page. To show the user, who may pick one
    /// (see [`Client::with_certificates`]).
    pub fn client_certificate_requested(&self) -> bool {
        self.tls.asked.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The websocket's TLS, the same checks as REST's.
    pub(crate) fn websocket_tls(&self) -> Arc<rustls::ClientConfig> {
        self.tls.websocket.clone()
    }

    /// Logs in. With 2FA, the first attempt fails with an [`ApiError`] whose
    /// kind is `TwoFactorRequired`; retry with the code in the request.
    ///
    /// Pass the result's [`LoginData::credentials`] to [`Client::session`].
    pub async fn login(&self, request: &LoginRequest) -> Result<LoginData, Error> {
        let response: LoginResponse = send(self.post("/api/v1/login").json(request)).await?;
        Ok(response.data)
    }

    /// The URL of an avatar, `size`×`size` pixels. Works without logging in,
    /// unless the server requires a login for avatars: see [`Session::avatar`].
    pub fn avatar_url(&self, of: AvatarOf, size: u32) -> String {
        format!("{}{}", self.server, of.path(size))
    }

    /// The server's base URL, as given to [`Client::new`] (without a trailing slash).
    pub fn server(&self) -> &str {
        &self.server
    }

    /// The server's version. Needs no login, so it also checks that a URL
    /// really points at a Rocket.Chat server.
    pub async fn server_info(&self) -> Result<ServerInfo, Error> {
        send(self.get("/api/info")).await
    }

    /// Some of the settings anyone may read, by ID (e.g. `Site_Name`, the
    /// server's name as its admin set it). Needs no login. Only those asked
    /// for are returned, even from a server too old (before 7.0) to filter.
    pub async fn public_settings(&self, ids: &[&str]) -> Result<Vec<PublicSetting>, Error> {
        let request = self
            .get("/api/v1/settings.public")
            .query(&[("_id", ids.join(","))]);
        let response: PublicSettingsResponse = send(request).await?;
        Ok(response
            .settings
            .into_iter()
            .filter(|setting| ids.contains(&setting.id.as_str()))
            .collect())
    }

    /// How the server lets people in: password login, resets, sign-ups.
    /// Needs no login; for a login screen to offer only what works.
    pub async fn login_options(&self) -> Result<LoginOptions, Error> {
        let settings = self.public_settings(LoginOptions::SETTINGS).await?;
        Ok(LoginOptions::from_settings(&settings))
    }

    /// What the server lets people change about their own account. Needs no
    /// login; for an account page to offer only what works.
    pub async fn account_options(&self) -> Result<AccountOptions, Error> {
        let settings = self.public_settings(AccountOptions::SETTINGS).await?;
        Ok(AccountOptions::from_settings(&settings))
    }

    /// The single sign-on services the server offers (those with a button on
    /// its login page). Needs no login. Whether they can log an app in
    /// depends on the server: see [`LoginOptions::single_sign_on_reaches_apps`].
    pub async fn login_services(&self) -> Result<Vec<LoginService>, Error> {
        let response: LoginServicesResponse = send(self.get("/api/v1/settings.oauth")).await?;
        Ok(response
            .services
            .into_iter()
            .filter(|service| service.show_button)
            .map(Into::into)
            .collect())
    }

    /// Where to send a browser to log in with `service` (a
    /// [`LoginService::service`]) for an app. Once done there, the server's
    /// page opens a `rocketchat://auth?host=…&token=…&userId=…` link (see
    /// [`crate::link::Link::Login`]); pass its user ID and token to
    /// [`Client::session`] as [`Credentials`].
    pub fn single_sign_on_url(&self, service: &str, client: LoginClient) -> String {
        // The service's name as one path segment, escaped as paths are.
        let segment: String = url::Url::parse("x:/")
            .map(|mut url| {
                url.set_path(service);
                url.path().trim_start_matches('/').replace('/', "%2F")
            })
            .unwrap_or_default();
        format!(
            "{}/oauth/{segment}?loginClient={}",
            self.server,
            client.as_str()
        )
    }

    /// The rules a new password must follow. Needs no login.
    pub async fn password_policy(&self) -> Result<PasswordPolicy, Error> {
        let response: PasswordPolicyResponse = send(self.get("/api/v1/pw.getPolicy")).await?;
        Ok(response.into())
    }

    /// Makes an account, where the server allows it (see [`Client::login_options`]).
    /// Log in with it afterwards, which fails while it awaits an admin's
    /// approval (`error-user-is-not-activated`) or, where the server requires
    /// it, until the email address is confirmed (`error-invalid-email`).
    ///
    /// Refusals come as an [`crate::error::ApiError`]: its [`code`](crate::error::ApiError::code)
    /// is e.g. `error-user-registration-disabled`, `error-password-policy-not-met`
    /// (`details` lists the rules broken) or `error-invalid-domain`; some only
    /// have a sentence ("Username is already in use"). Servers allow one
    /// sign-up a minute from an address (`error-too-many-requests`).
    pub async fn sign_up(&self, request: &SignUpRequest) -> Result<SignedUp, Error> {
        let response: SignUpResponse =
            send(self.post("/api/v1/users.register").json(request)).await?;
        Ok(response.user)
    }

    /// Asks the server to email a link for setting a new password. Needs no login.
    ///
    /// Succeeds for any address, known or not, so the answer doesn't tell who has
    /// an account. Fails if the server doesn't allow resets: see
    /// [`LoginOptions::password_reset`].
    pub async fn forgot_password(&self, email: &str) -> Result<(), Error> {
        let request = self
            .post("/api/v1/users.forgotPassword")
            .json(&json!({ "email": email }));
        send_raw(request).await?;
        Ok(())
    }

    /// Whether an invite (the token at the end of its `/invite/<token>`
    /// link) can still be used: not expired, not used up. Needs no login.
    pub async fn check_invite(&self, token: &str) -> Result<bool, Error> {
        let request = self
            .post("/api/v1/validateInviteToken")
            .json(&json!({ "token": token }));
        let response: ValidateInviteResponse = send(request).await?;
        Ok(response.valid)
    }

    /// An authenticated session, from a login or from a personal access token.
    pub fn session(&self, credentials: Credentials) -> Session {
        Session {
            client: self.clone(),
            credentials,
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.http.get(format!("{}{path}", self.server))
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.http.post(format!("{}{path}", self.server))
    }

    fn get_file(&self, path: &str) -> RequestBuilder {
        self.files
            .get(format!("{}{path}", self.server))
            .timeout(FILE_TIMEOUT)
    }
}

/// How long to wait for a connection to the server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long an API request may take, from connecting to the last byte of
/// the answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a file upload or download may take: files can be big.
const FILE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Follows redirects (up to 10, as reqwest does by default) only while they
/// stay on the same scheme, host and port as the request.
fn same_server_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let origin = attempt.previous().first().map(|url| url.origin());
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if origin != Some(attempt.url().origin()) {
            attempt.error("refused a redirect to another server")
        } else {
            attempt.follow()
        }
    })
}

/// A logged-in connection: every request carries the user's credentials.
///
/// Cheap to clone, like [`Client`].
#[derive(Debug, Clone)]
pub struct Session {
    client: Client,
    credentials: Credentials,
}

impl Session {
    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn credentials(&self) -> &Credentials {
        &self.credentials
    }

    /// The logged-in user. Also a cheap way to check that the credentials still work.
    pub async fn me(&self) -> Result<User, Error> {
        send(self.authenticate(self.client.get("/api/v1/me"))).await
    }

    /// Your own account, all an account page shows (see
    /// [`Client::account_options`] for what may change).
    pub async fn profile(&self) -> Result<Profile, Error> {
        let raw: RawProfile = send(self.authenticate(self.client.get("/api/v1/me"))).await?;
        Ok(raw.into())
    }

    /// Changes your own account; answers with it as changed. A new email or
    /// password needs `check`: without it, or with a wrong one, the error's
    /// kind is `TwoFactorRequired` or `TwoFactorInvalid`, naming the method
    /// (an authenticator app, an emailed code, or else the password); retry
    /// with its code. A new password logs out every other session.
    pub async fn update_profile(
        &self,
        changes: &ProfileChanges,
        check: Option<&TwoFactorCode>,
    ) -> Result<Profile, Error> {
        #[derive(Deserialize)]
        struct Response {
            user: RawProfile,
        }
        let request = self
            .authenticate(self.client.post("/api/v1/users.updateOwnBasicInfo"))
            .json(&serde_json::json!({ "data": changes }));
        let response: Response = send(with_check(request, check)).await?;
        Ok(response.user.into())
    }

    // 2FA, your own. The REST calls arrived in Rocket.Chat 8.8 (before, the
    // same were realtime methods, which 9.0 removed). Turning a kind on or
    // off is confirmed like a sensitive profile change: without `check`, a
    // server that wants one says so with a 2FA challenge (see
    // [`ApiErrorKind::TwoFactorRequired`](crate::error::ApiErrorKind)).

    /// Starts setting up 2FA with an authenticator app: the secret for it.
    /// Nothing changes until [`Session::finish_app_two_factor`].
    pub async fn start_app_two_factor(
        &self,
        check: Option<&TwoFactorCode>,
    ) -> Result<AppTwoFactorSetup, Error> {
        #[derive(Deserialize)]
        struct Response {
            secret: String,
            url: String,
        }
        let request = self
            .authenticate(self.client.post("/api/v1/users.enableTotp"))
            .json(&json!({}));
        let response: Response = send(with_check(request, check)).await?;
        Ok(AppTwoFactorSetup {
            secret: response.secret,
            url: response.url,
        })
    }

    /// Finishes setting up 2FA with an app, with a `code` the app shows: from
    /// then on it's on. Returns the backup codes, each good for one login
    /// instead of the app's; the server won't show them again. A wrong code
    /// is an `invalid-totp` error.
    pub async fn finish_app_two_factor(
        &self,
        code: &str,
        check: Option<&TwoFactorCode>,
    ) -> Result<Vec<String>, Error> {
        let request = self
            .authenticate(self.client.post("/api/v1/users.validateTotp"))
            .json(&json!({ "code": code }));
        let response: BackupCodesResponse = send(with_check(request, check)).await?;
        Ok(response.codes)
    }

    /// Turns 2FA with an app off, with a `code` it shows or a backup code.
    /// A wrong one is an `invalid-totp` error.
    pub async fn stop_app_two_factor(&self, code: &str) -> Result<(), Error> {
        #[derive(Deserialize)]
        struct Response {
            disabled: bool,
        }
        let request = self
            .authenticate(self.client.post("/api/v1/users.disableTotp"))
            .json(&json!({ "code": code }));
        let response: Response = send(request).await?;
        // A wrong code is a success that disabled nothing.
        if response.disabled {
            Ok(())
        } else {
            Err(wrong_code())
        }
    }

    /// New backup codes, with a `code` the app shows; the old ones stop
    /// working. A wrong code is an `invalid-totp` error.
    pub async fn new_backup_codes(&self, code: &str) -> Result<Vec<String>, Error> {
        let request = self
            .authenticate(self.client.post("/api/v1/users.regenerateTotpCodes"))
            .json(&json!({ "code": code }));
        let response: BackupCodesResponse = send(request).await?;
        // Likewise: a wrong code comes back as a success without codes.
        if response.codes.is_empty() {
            return Err(wrong_code());
        }
        Ok(response.codes)
    }

    /// Your personal access tokens. Without the permission to have any
    /// (`create-personal-access-tokens`), an `error-unauthorized` error.
    pub async fn access_tokens(&self) -> Result<Vec<crate::user::AccessToken>, Error> {
        #[derive(Deserialize)]
        struct Response {
            tokens: Vec<crate::user::AccessToken>,
        }
        let request = self.authenticate(self.client.get("/api/v1/users.getPersonalAccessTokens"));
        let response: Response = send(request).await?;
        Ok(response.tokens)
    }

    /// Makes a personal access token called `name`, which gets in without
    /// 2FA's second check if `ignore_two_factor`; returns the token, which
    /// the server never shows again. Needs a second check; a name already
    /// used is an `error-token-already-exists` error.
    pub async fn make_access_token(
        &self,
        name: &str,
        ignore_two_factor: bool,
        check: Option<&TwoFactorCode>,
    ) -> Result<String, Error> {
        let request = self
            .authenticate(
                self.client
                    .post("/api/v1/users.generatePersonalAccessToken"),
            )
            .json(&json!({ "tokenName": name, "bypassTwoFactor": ignore_two_factor }));
        let response: TokenResponse = send(with_check(request, check)).await?;
        Ok(response.token)
    }

    /// Replaces the token called `name` with a new one, which it returns;
    /// the old one stops working at once. Needs a second check.
    pub async fn regenerate_access_token(
        &self,
        name: &str,
        check: Option<&TwoFactorCode>,
    ) -> Result<String, Error> {
        let request = self
            .authenticate(
                self.client
                    .post("/api/v1/users.regeneratePersonalAccessToken"),
            )
            .json(&json!({ "tokenName": name }));
        let response: TokenResponse = send(with_check(request, check)).await?;
        Ok(response.token)
    }

    /// Removes the token called `name`. Needs a second check.
    pub async fn remove_access_token(
        &self,
        name: &str,
        check: Option<&TwoFactorCode>,
    ) -> Result<(), Error> {
        let request = self
            .authenticate(self.client.post("/api/v1/users.removePersonalAccessToken"))
            .json(&json!({ "tokenName": name }));
        send_raw(with_check(request, check)).await.map(drop)
    }

    /// Asks the server for an export of your data: as HTML pages to read, or
    /// with `full`, as JSON. Asking again within a day gives the same export
    /// with how far it got, and once it's ready, where to download it. The
    /// server may turn exports off (`UserData_EnableDownload`, see
    /// [`crate::server::AccountOptions::download_data`]).
    pub async fn request_data_export(&self, full: bool) -> Result<crate::user::DataExport, Error> {
        let request = self
            .authenticate(self.client.get("/api/v1/users.requestDataDownload"))
            .query(&[("fullExport", if full { "true" } else { "false" })]);
        let response: crate::user::RawDataExport = send(request).await?;
        Ok(response.into())
    }

    /// The server's roles, with whether each requires 2FA.
    pub async fn roles(&self) -> Result<Vec<crate::user::Role>, Error> {
        #[derive(Deserialize)]
        struct Response {
            roles: Vec<crate::user::Role>,
        }
        let request = self.authenticate(self.client.get("/api/v1/roles.list"));
        let response: Response = send(request).await?;
        Ok(response.roles)
    }

    /// How many backup codes are left unused (with 2FA by app on).
    pub async fn backup_codes_left(&self) -> Result<u32, Error> {
        #[derive(Deserialize)]
        struct Response {
            remaining: u32,
        }
        let request = self.authenticate(self.client.get("/api/v1/users.totpCodesRemaining"));
        let response: Response = send(request).await?;
        Ok(response.remaining)
    }

    /// Turns on 2FA with codes by email. Needs a verified email address:
    /// otherwise an `error-invalid-user` error.
    pub async fn start_email_two_factor(&self) -> Result<(), Error> {
        let request = self
            .authenticate(self.client.post("/api/v1/users.2fa.enableEmail"))
            .json(&json!({}));
        send_raw(request).await.map(drop)
    }

    /// Turns off 2FA with codes by email.
    pub async fn stop_email_two_factor(&self, check: Option<&TwoFactorCode>) -> Result<(), Error> {
        let request = self
            .authenticate(self.client.post("/api/v1/users.2fa.disableEmail"))
            .json(&json!({}));
        send_raw(with_check(request, check)).await.map(drop)
    }

    /// Users' statuses (online, away, busy). Servers list only users who are
    /// around: anyone missing is offline. Keep up with changes through
    /// [`crate::Realtime::subscribe_presence`]. Empty if the server has
    /// presence turned off.
    /// Your own status, as you set it (the server may still show you as
    /// offline while nothing of yours is connected).
    pub async fn my_status(&self) -> Result<UserStatus, Error> {
        #[derive(Deserialize)]
        struct StatusResponse {
            status: UserStatus,
        }
        let response: StatusResponse =
            send(self.authenticate(self.client.get("/api/v1/users.getStatus"))).await?;
        Ok(response.status)
    }

    /// Sets your own status. Offline ("invisible") may be refused: servers
    /// can switch it off.
    pub async fn set_status(&self, status: UserStatus) -> Result<(), Error> {
        let status = status.as_str().ok_or(Error::UnknownStatus)?;
        let request = self
            .client
            .post("/api/v1/users.setStatus")
            .json(&json!({ "status": status }));
        send_raw(self.authenticate(request)).await?;
        Ok(())
    }

    pub async fn presence(&self) -> Result<Vec<Presence>, Error> {
        let response: PresenceResponse =
            send(self.authenticate(self.client.get("/api/v1/users.presence"))).await?;
        Ok(response.users)
    }

    /// The server's custom emoji: `:name:` (or an alias) in messages, with a
    /// picture at [`CustomEmoji::path`].
    pub async fn custom_emojis(&self) -> Result<Vec<CustomEmoji>, Error> {
        let response: CustomEmojiResponse =
            send(self.authenticate(self.client.get("/api/v1/emoji-custom.list"))).await?;
        Ok(response.emojis.update)
    }

    /// Fetches something on the server by its path (a custom emoji's
    /// picture), with the user's credentials.
    pub async fn download_path(&self, path: &str) -> Result<Download, Error> {
        self.fetch_file(path).await
    }

    /// Every room the user belongs to, hidden ones included (see
    /// [`Subscription::open`]), in no particular order.
    pub async fn subscriptions(&self) -> Result<Vec<Subscription>, Error> {
        let response: SubscriptionsResponse =
            send(self.authenticate(self.client.get("/api/v1/subscriptions.get"))).await?;
        Ok(response.update)
    }

    /// The rooms the user is in, with what's shared by everyone in them, like
    /// when the last message was sent. Pair with [`Self::subscriptions`] by room ID.
    pub async fn rooms(&self) -> Result<Vec<Room>, Error> {
        let response: RoomsResponse =
            send(self.authenticate(self.client.get("/api/v1/rooms.get"))).await?;
        Ok(response.update)
    }

    /// Up to `count` messages in a room, **newest first** (as the server sends them).
    ///
    /// With `before: None`, the latest messages. To page back, pass the oldest
    /// message's [`Message::sent_at`] from the previous call: only messages sent
    /// strictly before it come back, so none repeat. An empty result means
    /// there's nothing older.
    ///
    /// Takes the room's kind because each kind has its own endpoint. Livechat
    /// rooms aren't supported.
    pub async fn history(
        &self,
        room_id: &str,
        kind: RoomKind,
        count: u32,
        before: Option<Timestamp>,
    ) -> Result<Vec<Message>, Error> {
        let path = match kind {
            RoomKind::Channel => "/api/v1/channels.history",
            RoomKind::Group => "/api/v1/groups.history",
            RoomKind::Direct => "/api/v1/dm.history",
            RoomKind::Livechat | RoomKind::Unknown => {
                return Err(Error::UnsupportedRoomKind(kind));
            }
        };
        let mut query = vec![("roomId", room_id.to_owned()), ("count", count.to_string())];
        if let Some(before) = before {
            // `latest` is the end of the time range; it's exclusive unless `inclusive=true`.
            query.push(("latest", before.to_string()));
        }
        let request = self.client.get(path).query(&query);
        let response: HistoryResponse = send(self.authenticate(request)).await?;
        Ok(response.messages)
    }

    /// Messages in a room that match `text`: up to `count`, skipping the
    /// first `offset`. The server reads `text` itself: plain words, or a
    /// regular expression between slashes (`/deploy(ed)?/i`), and words
    /// such as `from:username`, `has:url` or `before:`.
    pub async fn search(
        &self,
        room_id: &str,
        text: &str,
        count: usize,
        offset: usize,
    ) -> Result<Vec<Message>, Error> {
        let request = self.client.get("/api/v1/chat.search").query(&[
            ("roomId", room_id.to_owned()),
            ("searchText", text.to_owned()),
            ("count", count.to_string()),
            ("offset", offset.to_string()),
        ]);
        let response: HistoryResponse = send(self.authenticate(request)).await?;
        Ok(response.messages)
    }

    /// What changed in a room after `since`: messages sent or changed, and
    /// messages deleted. To keep a stored copy of a room current, pass the
    /// newest [`Message::updated_at`] (or [`crate::message::DeletedMessage::deleted_at`])
    /// you've seen.
    pub async fn sync_messages(
        &self,
        room_id: &str,
        since: Timestamp,
    ) -> Result<MessageChanges, Error> {
        let query = [
            ("roomId", room_id.to_owned()),
            ("lastUpdate", since.to_string()),
        ];
        let request = self.client.get("/api/v1/chat.syncMessages").query(&query);
        let response: SyncResponse = send(self.authenticate(request)).await?;
        Ok(response.result.into())
    }

    /// The replies in the thread started by `thread_id`, oldest first: up to
    /// `count`, skipping the first `offset`. The thread's first message
    /// isn't among them. Most replies are only here, not in the room's
    /// history (see [`Message::also_in_room`]).
    pub async fn thread_replies(
        &self,
        thread_id: &str,
        count: usize,
        offset: usize,
    ) -> Result<ThreadPage, Error> {
        let request = self.client.get("/api/v1/chat.getThreadMessages").query(&[
            ("tmid", thread_id.to_owned()),
            ("count", count.to_string()),
            ("offset", offset.to_string()),
            ("sort", r#"{"ts":1}"#.to_owned()),
        ]);
        let response: ThreadResponse = send(self.authenticate(request)).await?;
        Ok(ThreadPage {
            replies: response.messages,
            total: response.total,
        })
    }

    /// The direct-message room with `username`, created if there isn't one yet.
    ///
    /// With the user's own username, this is their note-to-self room.
    pub async fn direct_room(&self, username: &str) -> Result<Room, Error> {
        let request = self
            .client
            .post("/api/v1/dm.create")
            .json(&json!({ "username": username }));
        let response: DirectRoomResponse = send(self.authenticate(request)).await?;
        Ok(response.room)
    }

    /// Joins the room an invite is for (its token: the end of its
    /// `/invite/<token>` link), and returns it. Already in it is fine.
    /// Fails with `error-invalid-token` for an unknown, expired or used-up
    /// invite.
    pub async fn use_invite(&self, token: &str) -> Result<InvitedRoom, Error> {
        let request = self
            .client
            .post("/api/v1/useInviteToken")
            .json(&json!({ "token": token }));
        let response: UseInviteResponse = send(self.authenticate(request)).await?;
        Ok(response.room)
    }

    /// Sends a message, Markdown and all. Returns it as the server stored it.
    pub async fn send(&self, room_id: &str, text: &str) -> Result<Message, Error> {
        self.send_message(json!({ "rid": room_id, "msg": text }))
            .await
    }

    /// Like [`Session::send`], but the message gets the ID `id`, made with
    /// [`crate::message::new_id`]. Knowing it in advance, a client can show
    /// the message before the server has it, and recognise the server's copy
    /// (from this reply or from realtime) when it comes.
    pub async fn send_with_id(
        &self,
        room_id: &str,
        id: &str,
        text: &str,
    ) -> Result<Message, Error> {
        self.send_message(json!({ "_id": id, "rid": room_id, "msg": text }))
            .await
    }

    async fn send_message(&self, message: Value) -> Result<Message, Error> {
        let request = self
            .client
            .post("/api/v1/chat.sendMessage")
            .json(&json!({ "message": message }));
        let response: MessageResponse = send(self.authenticate(request)).await?;
        Ok(response.message)
    }

    /// Uploads a file to a room, the first of two steps: it isn't in the
    /// room until [`Session::send_upload`] sends it, within a day.
    /// [`Session::send_file`] does both. Needs Rocket.Chat 6.10 or later;
    /// the server may refuse a file too big or of a type it doesn't allow.
    pub async fn upload(
        &self,
        room_id: &str,
        name: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Uploaded, Error> {
        let file = reqwest::multipart::Part::bytes(bytes)
            .file_name(name.to_owned())
            .mime_str(content_type)?;
        let form = reqwest::multipart::Form::new().part("file", file);
        let path = format!("/api/v1/rooms.media/{}", avatar::encode(room_id));
        let request = self
            .client
            .post(&path)
            .multipart(form)
            .timeout(FILE_TIMEOUT);
        let response: UploadResponse = send(self.authenticate(request)).await?;
        Ok(response.file)
    }

    /// Sends a file uploaded with [`Session::upload`] as a message, with
    /// whatever goes with it. Returns the message as the server stored it.
    pub async fn send_upload(
        &self,
        room_id: &str,
        file_id: &str,
        with: &FileMessage,
    ) -> Result<Message, Error> {
        let path = format!(
            "/api/v1/rooms.mediaConfirm/{}/{}",
            avatar::encode(room_id),
            avatar::encode(file_id)
        );
        let request = self.client.post(&path).json(with);
        let response: MessageResponse = send(self.authenticate(request)).await?;
        Ok(response.message)
    }

    /// Uploads a file and sends it as a message: [`Session::upload`], then
    /// [`Session::send_upload`].
    pub async fn send_file(
        &self,
        room_id: &str,
        name: &str,
        content_type: &str,
        bytes: Vec<u8>,
        with: &FileMessage,
    ) -> Result<Message, Error> {
        let uploaded = self.upload(room_id, name, content_type, bytes).await?;
        self.send_upload(room_id, &uploaded.id, with).await
    }

    /// Replaces a message's text. Returns the edited message.
    pub async fn edit(
        &self,
        room_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<Message, Error> {
        let request = self.client.post("/api/v1/chat.update").json(&json!({
            "roomId": room_id,
            "msgId": message_id,
            "text": text,
        }));
        let response: MessageResponse = send(self.authenticate(request)).await?;
        Ok(response.message)
    }

    /// Deletes a message. Depending on server settings, the room may keep a
    /// "message removed" placeholder (a system message of kind `rm`).
    pub async fn delete(&self, room_id: &str, message_id: &str) -> Result<(), Error> {
        let request = self
            .client
            .post("/api/v1/chat.delete")
            .json(&json!({ "roomId": room_id, "msgId": message_id }));
        // Only success matters; the body just echoes the message's ID.
        send_raw(self.authenticate(request)).await?;
        Ok(())
    }

    /// Adds (`on`) or takes back your reaction to a message. `emoji` is a
    /// short name, with or without its colons (`thumbsup`, `:thumbsup:`),
    /// and must exist: an ordinary emoji's JoyPixels name, or a custom one's.
    /// Setting what's already set changes nothing.
    pub async fn react(&self, message_id: &str, emoji: &str, on: bool) -> Result<(), Error> {
        let request = self.client.post("/api/v1/chat.react").json(&json!({
            "messageId": message_id,
            "emoji": emoji,
            "shouldReact": on,
        }));
        // Only success matters: the body is just `{"success": true}`.
        send_raw(self.authenticate(request)).await?;
        Ok(())
    }

    /// Channels in the server's directory whose name matches `text` (all
    /// of them if it's empty), at most `count`, the most members first.
    pub async fn find_channels(
        &self,
        text: &str,
        count: u32,
    ) -> Result<Vec<DirectoryChannel>, Error> {
        self.directory(text, "channels", count).await
    }

    /// People in the server's directory whose name or username matches
    /// `text`, at most `count`.
    pub async fn find_users(&self, text: &str, count: u32) -> Result<Vec<DirectoryUser>, Error> {
        self.directory(text, "users", count).await
    }

    async fn directory<T: serde::de::DeserializeOwned>(
        &self,
        text: &str,
        kind: &str,
        count: u32,
    ) -> Result<Vec<T>, Error> {
        let mut query = vec![
            ("text", text.to_owned()),
            ("type", kind.to_owned()),
            ("count", count.to_string()),
        ];
        if kind == "channels" {
            query.push(("sort", r#"{"usersCount":-1}"#.to_owned()));
        }
        let request = self.client.get("/api/v1/directory").query(&query);
        let response: DirectoryResponse<T> = send(self.authenticate(request)).await?;
        Ok(response.result)
    }

    /// Joins a public channel.
    pub async fn join_channel(&self, room_id: &str) -> Result<(), Error> {
        let request = self
            .client
            .post("/api/v1/channels.join")
            .json(&json!({ "roomId": room_id }));
        send_raw(self.authenticate(request)).await?;
        Ok(())
    }

    /// Marks everything in a room as read.
    pub async fn mark_read(&self, room_id: &str) -> Result<(), Error> {
        let request = self
            .client
            .post("/api/v1/subscriptions.read")
            .json(&json!({ "roomId": room_id }));
        send_raw(self.authenticate(request)).await?;
        Ok(())
    }

    /// Downloads an avatar, `size`×`size` pixels, logged in.
    pub async fn avatar(&self, of: AvatarOf<'_>, size: u32) -> Result<Avatar, Error> {
        let Download {
            content_type,
            bytes,
        } = self.fetch_file(&of.path(size)).await?;
        Ok(Avatar {
            content_type,
            bytes,
        })
    }

    /// Sets your picture from an image file (PNG, JPEG, GIF, ...). The
    /// server answers before your account points at it (it does that on
    /// a 500 ms timer, on 8.9): [`Profile::avatar_etag`] changes once it has.
    pub async fn set_avatar(
        &self,
        name: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), Error> {
        let image = reqwest::multipart::Part::bytes(bytes)
            .file_name(name.to_owned())
            .mime_str(content_type)?;
        let form = reqwest::multipart::Form::new().part("image", image);
        let request = self
            .client
            .post("/api/v1/users.setAvatar")
            .multipart(form)
            .timeout(FILE_TIMEOUT);
        send_raw(self.authenticate(request)).await.map(drop)
    }

    /// Sets your picture from an image on the web, which the server fetches.
    /// Servers refuse addresses on private networks.
    pub async fn set_avatar_url(&self, url: &str) -> Result<(), Error> {
        let request = self
            .client
            .post("/api/v1/users.setAvatar")
            .json(&serde_json::json!({ "avatarUrl": url }));
        send_raw(self.authenticate(request)).await.map(drop)
    }

    /// Puts your picture back to the server's default (your initials).
    pub async fn reset_avatar(&self) -> Result<(), Error> {
        // The server wants to be told whose, even when it's your own.
        let request = self
            .client
            .post("/api/v1/users.resetAvatar")
            .json(&serde_json::json!({ "userId": self.credentials.user_id }));
        send_raw(self.authenticate(request)).await.map(drop)
    }

    /// Downloads a file the server holds, logged in: e.g. an attachment's
    /// [`File::url`](crate::attachment::File::url). Takes a path on the
    /// server (`/file-upload/...`) or a full URL on it. Another server's URL
    /// is refused with [`Error::ForeignUrl`], so the login never leaves.
    pub async fn download(&self, url: &str) -> Result<Download, Error> {
        let path = path_on_server(self.client.server(), url)
            .ok_or_else(|| Error::ForeignUrl(url.to_owned()))?;
        self.fetch_file(path).await
    }

    /// Files (avatars, uploads) ignore the auth headers; they take the
    /// credentials as cookies.
    async fn fetch_file(&self, path: &str) -> Result<Download, Error> {
        let cookies = format!(
            "rc_uid={}; rc_token={}",
            self.credentials.user_id, self.credentials.auth_token
        );
        let request = self
            .client
            .get_file(path)
            .header(reqwest::header::COOKIE, cookies);
        let response = send_raw(request).await?;
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = response.bytes().await?.to_vec();
        Ok(Download {
            content_type,
            bytes,
        })
    }

    /// Invalidates the auth token on the server.
    ///
    /// Takes `self`, so this session can't be used afterwards.
    pub async fn logout(self) -> Result<(), Error> {
        // Only success matters. The docs promise a JSON message, but servers
        // have been seen to answer with an empty body, so the body is not read.
        send_raw(self.authenticate(self.client.post("/api/v1/logout"))).await?;
        Ok(())
    }

    fn authenticate(&self, request: RequestBuilder) -> RequestBuilder {
        request
            .header("X-User-Id", &self.credentials.user_id)
            .header("X-Auth-Token", &self.credentials.auth_token)
    }
}

/// The path part of `url` if it's on `server`: a path as is (`/x`, but not
/// `//host/x`, which is another host), or a full URL starting with the
/// server's (and not just its name: `https://chat.example.com.evil/`).
fn path_on_server<'a>(server: &str, url: &'a str) -> Option<&'a str> {
    if url.starts_with('/') {
        return (!url.starts_with("//")).then_some(url);
    }
    url.strip_prefix(server)
        .filter(|path| path.starts_with('/'))
}

/// Sends a request and parses a successful answer as `T`.
async fn send<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Error> {
    let response = send_raw(request).await?;
    let status = response.status().as_u16();
    let body = response.bytes().await?;
    serde_json::from_slice(&body).map_err(|source| Error::UnexpectedResponse { status, source })
}

/// Sends a request. A successful response is returned with its body unread;
/// any other is turned into an error, its body parsed as an [`ApiError`].
async fn send_raw(request: RequestBuilder) -> Result<Response, Error> {
    let response = request.send().await?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    let body = response.bytes().await?;
    let api_error: ApiError =
        serde_json::from_slice(&body).map_err(|source| Error::UnexpectedResponse {
            status: status.as_u16(),
            source,
        })?;
    Err(api_error.into())
}

/// A request with a 2FA check in its headers, if there is one.
fn with_check(request: RequestBuilder, check: Option<&TwoFactorCode>) -> RequestBuilder {
    match check.and_then(|check| Some((check, check.method.as_str()?))) {
        Some((check, method)) => request
            .header("x-2fa-code", &check.code)
            .header("x-2fa-method", method),
        None => request,
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

#[derive(Deserialize)]
struct BackupCodesResponse {
    #[serde(default)]
    codes: Vec<String>,
}

/// What a wrong 2FA code would have been, for calls whose server says
/// "success" to one: the same `invalid-totp` as the others.
fn wrong_code() -> Error {
    Error::Api(Box::new(ApiError {
        error: "invalid-totp".into(),
        message: "The code was wrong".into(),
        details: None,
        error_type: Some("invalid-totp".into()),
    }))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::{Client, path_on_server};
    use crate::server::LoginClient;

    #[test]
    fn single_sign_on_url() {
        let client = Client::new("https://chat.example.com").unwrap();
        assert_eq!(
            client.single_sign_on_url("github", LoginClient::Desktop),
            "https://chat.example.com/oauth/github?loginClient=desktop"
        );
        assert_eq!(
            client.single_sign_on_url("my sso/x", LoginClient::Mobile),
            "https://chat.example.com/oauth/my%20sso%2Fx?loginClient=mobile"
        );
    }

    #[test]
    fn downloads_stay_on_the_server() {
        let server = "https://chat.example.com";
        assert_eq!(
            path_on_server(server, "/file-upload/a/b.png"),
            Some("/file-upload/a/b.png")
        );
        assert_eq!(
            path_on_server(server, "https://chat.example.com/file-upload/a"),
            Some("/file-upload/a")
        );
        assert_eq!(path_on_server(server, "//evil.com/a"), None);
        assert_eq!(
            path_on_server(server, "https://chat.example.com.evil.com/a"),
            None
        );
        assert_eq!(
            path_on_server(server, "https://evil.com/file-upload/a"),
            None
        );
        assert_eq!(path_on_server(server, "http://chat.example.com/a"), None);
    }

    /// A one-request-at-a-time HTTP server on localhost that answers every
    /// request with `answer(path)`. Returns its base URL.
    fn serve(answer: impl Fn(&str) -> String + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let read = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..read]);
                let path = request.split(' ').nth(1).unwrap_or("/").to_owned();
                let _ = stream.write_all(answer(&path).as_bytes());
            }
        });
        url
    }

    fn redirect_to(location: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    const INFO: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 19\r\nConnection: close\r\n\r\n{\"version\":\"7.0.0\"}";

    #[tokio::test]
    async fn api_redirects_stay_on_the_server() {
        // Elsewhere: another port is another server.
        let elsewhere = serve(|_| INFO.to_owned());
        let server = serve(move |path| match path {
            "/api/info" => redirect_to("/moved"),
            "/moved" => INFO.to_owned(),
            _ => redirect_to(&format!("{elsewhere}/api/info")),
        });

        let client = Client::new(&server).unwrap();
        // /api/info redirects within the server: followed.
        client.server_info().await.unwrap();

        // Any other path redirects elsewhere: refused.
        let error = client.public_settings(&["x"]).await.unwrap_err();
        let super::Error::Http(error) = error else {
            panic!("expected an HTTP error, got {error:?}");
        };
        assert!(error.is_redirect(), "{error:?}");
    }
}
