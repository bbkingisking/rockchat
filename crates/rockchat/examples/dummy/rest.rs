//! The REST API: one function per endpoint the library uses, answering the
//! way the real server was seen to (see the probe), not just per the docs.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use crate::world::{self, Dates, Kind, World};

/// The world, shared by all requests. A plain mutex: no request holds it
/// across an `await`.
pub type Shared = Arc<Mutex<World>>;

type Params = Query<HashMap<String, String>>;

pub fn router(world: Shared) -> Router {
    Router::new()
        .route("/api/info", get(info))
        .route("/api/v1/login", post(login))
        .route("/api/v1/logout", post(logout))
        .route("/api/v1/users.forgotPassword", post(forgot_password))
        .route("/api/v1/users.register", post(sign_up))
        .route("/api/v1/users.updateOwnBasicInfo", post(update_profile))
        .route("/api/v1/users.setAvatar", post(set_avatar))
        .route("/api/v1/users.enableTotp", post(enable_totp))
        .route("/api/v1/users.validateTotp", post(validate_totp))
        .route("/api/v1/users.disableTotp", post(disable_totp))
        .route(
            "/api/v1/users.regenerateTotpCodes",
            post(regenerate_totp_codes),
        )
        .route(
            "/api/v1/users.totpCodesRemaining",
            get(totp_codes_remaining),
        )
        .route("/api/v1/roles.list", get(roles_list))
        .route("/api/v1/users.getPersonalAccessTokens", get(access_tokens))
        .route(
            "/api/v1/users.generatePersonalAccessToken",
            post(make_access_token),
        )
        .route(
            "/api/v1/users.regeneratePersonalAccessToken",
            post(regenerate_access_token),
        )
        .route(
            "/api/v1/users.removePersonalAccessToken",
            post(remove_access_token),
        )
        .route("/api/v1/users.2fa.enableEmail", post(enable_email_2fa))
        .route("/api/v1/users.2fa.disableEmail", post(disable_email_2fa))
        .route("/api/v1/users.resetAvatar", post(reset_avatar))
        .route("/api/v1/validateInviteToken", post(validate_invite))
        .route("/api/v1/useInviteToken", post(use_invite))
        .route("/api/v1/pw.getPolicy", get(password_policy))
        .route("/api/v1/me", get(me))
        .route("/api/v1/subscriptions.get", get(subscriptions))
        .route("/api/v1/rooms.get", get(rooms))
        .route("/api/v1/channels.history", get(channels_history))
        .route("/api/v1/groups.history", get(groups_history))
        .route("/api/v1/dm.history", get(dm_history))
        .route("/api/v1/dm.create", post(dm_create))
        .route("/api/v1/directory", get(directory))
        .route("/api/v1/channels.join", post(join_channel))
        .route("/api/v1/chat.sendMessage", post(send_message))
        .route("/api/v1/chat.update", post(update_message))
        .route("/api/v1/chat.delete", post(delete_message))
        .route("/api/v1/chat.react", post(react))
        .route("/api/v1/subscriptions.read", post(mark_read))
        .route("/api/v1/users.presence", get(presence))
        .route("/api/v1/settings.public", get(public_settings))
        .route("/api/v1/settings.oauth", get(login_services))
        .route("/oauth/{service}", get(single_sign_on))
        .route("/api/v1/emoji-custom.list", get(custom_emoji_list))
        .route("/emoji-custom/{file}", get(custom_emoji_picture))
        .route("/api/v1/users.getStatus", get(my_status))
        .route("/api/v1/users.setStatus", post(set_my_status))
        .route("/api/v1/chat.syncMessages", get(sync_messages))
        .route("/api/v1/chat.getThreadMessages", get(thread_messages))
        .route("/api/v1/chat.search", get(search))
        .route("/api/v1/rooms.media/{rid}", post(upload_media))
        .route(
            "/api/v1/rooms.mediaConfirm/{rid}/{file_id}",
            post(confirm_media),
        )
        .route("/websocket", get(crate::ws::websocket))
        .route("/file-upload/{id}/{name}", get(file_upload))
        .route("/data-export/{id}", get(data_export_file))
        .route(
            "/api/v1/users.requestDataDownload",
            get(request_data_export),
        )
        .route("/og-image.png", get(og_image))
        .route("/avatar/{username}", get(user_avatar))
        .route("/avatar/room/{room_id}", get(room_avatar))
        .fallback(not_found)
        .with_state(world)
}

/// A success: the body plus `"success": true`.
fn ok(mut body: Value) -> Response {
    body["success"] = json!(true);
    axum::Json(body).into_response()
}

/// An error, in the real server's envelope.
fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = json!({ "status": "error", "success": false, "error": code, "message": message });
    (status, axum::Json(body)).into_response()
}

/// Exactly what the real server sends for a missing or dead token.
fn logged_out() -> Response {
    let sentence = "You must be logged in to do this.";
    error(StatusCode::UNAUTHORIZED, sentence, sentence)
}

fn bad_request(message: &str) -> Response {
    error(StatusCode::BAD_REQUEST, "error-invalid-params", message)
}

/// Whether the request carries a working user ID and token.
fn authorized(world: &World, headers: &HeaderMap) -> bool {
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    header("X-User-Id") == Some(world.me().id.as_str())
        && header("X-Auth-Token").is_some_and(|token| world.token_works(token))
}

/// Runs `f` on the world if the request is logged in.
fn with_auth(
    world: &Shared,
    headers: &HeaderMap,
    f: impl FnOnce(&mut World) -> Response,
) -> Response {
    let mut world = world.lock().unwrap();
    if !authorized(&world, headers) {
        return logged_out();
    }
    f(&mut world)
}

/// The version, as `DUMMY_VERSION` says (e.g. `8.0.1`, to look older than
/// rockchat is made for); 8.9.0 by default.
async fn info() -> Response {
    let version = std::env::var("DUMMY_VERSION").unwrap_or_else(|_| "8.9.0".into());
    ok(json!({ "version": format!("{version} (dummy)") }))
}

async fn login(State(world): State<Shared>, axum::Json(body): axum::Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let unauthorized = || error(StatusCode::UNAUTHORIZED, "Unauthorized", "Unauthorized");

    let token = if let Some(token) = body["resume"].as_str() {
        // Resuming needs no 2FA and returns the same token, as observed.
        if !world.token_works(token) {
            return unauthorized();
        }
        token.to_owned()
    } else {
        let user = body["user"].as_str().unwrap_or_default();
        let password = body["password"].as_str().unwrap_or_default();
        // An account made by signing up: the real server's refusals while it
        // can't log in yet, else in as us.
        let signed_up = world.sign_ups.iter().find(|account| {
            (account.username == user || account.email == user) && account.password == password
        });
        if let Some(account) = signed_up {
            if !account.active {
                let body = json!({
                    "success": false, "error": "error-user-is-not-activated", "status": "error",
                    "details": { "function": "Accounts.validateLoginAttempt" },
                    "message": "User is not activated",
                });
                return (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
            }
            if !account.confirmed {
                let body = json!({
                    "success": false, "error": "error-invalid-email", "status": "error",
                    "message": "Invalid email __email__",
                });
                return (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
            }
            println!(
                "{user} logged in, as {} (the world has one pair of eyes)",
                world::USERNAME
            );
        }
        // The password is checked before the code, as on the real server.
        else if user != world::USERNAME || password != world::PASSWORD {
            return unauthorized();
        }
        // The 2FA errors carry the challenge, as the real server's do.
        let two_factor = |code: &str, message: &str| {
            let body = json!({
                "status": "error", "success": false, "error": code, "message": message,
                "details": { "method": "totp", "codeGenerated": false, "availableMethods": ["totp"] },
            });
            (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response()
        };
        match body["code"].as_str() {
            // Off unless asked for: logging in is quicker without.
            _ if !world.profile.app_2fa => {}
            None => return two_factor("totp-required", "TOTP Required"),
            Some(code) if code == world::TWO_FACTOR_CODE => {}
            // A backup code does instead, once.
            Some(code) if world.profile.backup_codes.iter().any(|c| c == code) => {
                world.profile.backup_codes.retain(|c| c != code);
            }
            Some(_) => return two_factor("totp-invalid", "TOTP Invalid"),
        }
        world.issue_token()
    };

    let body = json!({
        "status": "success",
        "data": { "userId": world.me().id, "authToken": token, "me": world.user_json(0) },
    });
    axum::Json(body).into_response()
}

async fn logout(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(token) = headers.get("X-Auth-Token").and_then(|v| v.to_str().ok()) {
            world.forget_token(token);
        }
        // The real server answers 200 with an empty body.
        StatusCode::OK.into_response()
    })
}

async fn me(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| ok(world.me_json()))
}

/// Changes the tester's profile, as the real server does: a new email or
/// password needs a second check in the `x-2fa-*` headers, the 2FA code if
/// 2FA is on (`DUMMY_2FA=1`), otherwise the password's SHA-256. A new
/// password is accepted but not kept: the tester's stays `password`.
/// The second check a sensitive change needs, in the `x-2fa-*` headers:
/// the app's code with 2FA by app on, otherwise the password's SHA-256.
/// `None` if it passes; otherwise the challenge, as the real server sends it.
fn second_check(world: &World, headers: &HeaderMap) -> Option<Response> {
    let (method, wanted) = if world.profile.app_2fa {
        ("totp", world::TWO_FACTOR_CODE)
    } else {
        ("password", world::PASSWORD_SHA256)
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let (code, message) = match header("x-2fa-code") {
        None => ("totp-required", "TOTP Required"),
        Some(code) if code != wanted || header("x-2fa-method") != Some(method) => {
            ("totp-invalid", "TOTP Invalid")
        }
        Some(_) => return None,
    };
    let body = json!({
        "success": false, "error": format!("{message} [{code}]"), "errorType": code,
        "details": { "method": method, "codeGenerated": false, "availableMethods": [] },
    });
    Some((StatusCode::BAD_REQUEST, axum::Json(body)).into_response())
}

/// The secret the dummy hands out for 2FA by app; any app would do, as
/// the dummy only ever wants `TWO_FACTOR_CODE`.
const DUMMY_TOTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

/// Starts 2FA by app: the secret and the link for a QR code.
async fn enable_totp(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(refused) = second_check(world, &headers) {
            return refused;
        }
        ok(json!({
            "secret": DUMMY_TOTP_SECRET,
            "url": format!("otpauth://totp/Rocket.Chat%20dummy:{}?secret={DUMMY_TOTP_SECRET}", world::USERNAME),
        }))
    })
}

/// Finishes 2FA by app, given the app's code: on, with 12 backup codes.
async fn validate_totp(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(refused) = second_check(world, &headers) {
            return refused;
        }
        if body["code"].as_str() != Some(world::TWO_FACTOR_CODE) {
            return error(StatusCode::BAD_REQUEST, "invalid-totp", "[invalid-totp]");
        }
        world.profile.app_2fa = true;
        world.profile.backup_codes = new_backup_codes();
        println!(
            "{} turned on 2FA by app (code {})",
            world::USERNAME,
            world::TWO_FACTOR_CODE
        );
        ok(json!({ "codes": world.profile.backup_codes }))
    })
}

/// Turns 2FA by app off, given its code or a backup code. A wrong one is a
/// success that disabled nothing, as on the real server.
async fn disable_totp(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let code = body["code"].as_str().unwrap_or_default();
        let right =
            code == world::TWO_FACTOR_CODE || world.profile.backup_codes.iter().any(|c| c == code);
        if right && world.profile.app_2fa {
            world.profile.app_2fa = false;
            world.profile.backup_codes.clear();
            println!("{} turned off 2FA by app", world::USERNAME);
        }
        ok(json!({ "disabled": right }))
    })
}

/// New backup codes, given the app's code.
async fn regenerate_totp_codes(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        if !world.profile.app_2fa || body["code"].as_str() != Some(world::TWO_FACTOR_CODE) {
            return error(StatusCode::BAD_REQUEST, "invalid-totp", "invalid-totp");
        }
        world.profile.backup_codes = new_backup_codes();
        ok(json!({ "codes": world.profile.backup_codes }))
    })
}

async fn totp_codes_remaining(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        if !world.profile.app_2fa {
            return error(StatusCode::BAD_REQUEST, "invalid-totp", "[invalid-totp]");
        }
        ok(json!({ "remaining": world.profile.backup_codes.len() }))
    })
}

/// The roles, as the real server's built-in ones; `user` requires 2FA with
/// `DUMMY_REQUIRE_2FA=1`.
async fn roles_list(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |_| {
        let role = |id: &str, scope: &str, required: bool| json!({ "_id": id, "name": id, "scope": scope, "mandatory2fa": required, "protected": true });
        ok(json!({ "roles": [
            role("admin", "Users", false),
            role("moderator", "Subscriptions", false),
            role("owner", "Subscriptions", false),
            role("user", "Users", world::requires_two_factor()),
            role("bot", "Users", false),
        ] }))
    })
}

/// Twelve backup codes, eight letters and digits each, as the real server's;
/// made up from the clock (a dummy needs no better).
fn new_backup_codes() -> Vec<String> {
    let text = random_text(12 * 8);
    text.as_bytes()
        .chunks(8)
        .map(|code| String::from_utf8_lossy(code).into_owned())
        .collect()
}

/// `len` letters and digits, made up from the clock.
fn random_text(len: usize) -> String {
    const CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut state = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        | 1;
    let mut next = || {
        // xorshift64
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        CHARS[(state % CHARS.len() as u64) as usize] as char
    };
    (0..len).map(|_| next()).collect()
}

/// Without the permission, as the real server (8.9): listing fails with
/// the code only in `error`'s sentence; the others with `not-authorized`.
fn no_access_tokens(listing: bool) -> Option<Response> {
    if world::access_tokens_allowed() {
        return None;
    }
    let body = if listing {
        json!({ "success": false,
            "error": "User does not have the permissions required for this action [error-unauthorized]" })
    } else {
        json!({ "success": false, "error": "Not Authorized [not-authorized]",
            "errorType": "not-authorized" })
    };
    Some((StatusCode::BAD_REQUEST, axum::Json(body)).into_response())
}

/// An error as the real server words most: a sentence with the code in
/// brackets, and the code again in `errorType`.
fn typed_error(code: &str, sentence: &str) -> Response {
    let body =
        json!({ "success": false, "error": format!("{sentence} [{code}]"), "errorType": code });
    (StatusCode::BAD_REQUEST, axum::Json(body)).into_response()
}

async fn access_tokens(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(refused) = no_access_tokens(true) {
            return refused;
        }
        let tokens: Vec<_> = world
            .profile
            .access_tokens
            .iter()
            .map(|(name, made, token, ignores)| {
                json!({
                    "name": name,
                    "createdAt": Dates::Iso.of(*made),
                    "lastTokenPart": token[token.len() - 6..],
                    "bypassTwoFactor": ignores,
                })
            })
            .collect();
        ok(json!({ "tokens": tokens }))
    })
}

async fn make_access_token(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(refused) = no_access_tokens(false).or_else(|| second_check(world, &headers)) {
            return refused;
        }
        let name = body["tokenName"].as_str().unwrap_or("").trim().to_owned();
        if name.is_empty() {
            return error(
                StatusCode::BAD_REQUEST,
                "The 'tokenName' param is required",
                "",
            );
        }
        if world
            .profile
            .access_tokens
            .iter()
            .any(|token| token.0 == name)
        {
            return typed_error(
                "error-token-already-exists",
                "A token with this name already exists",
            );
        }
        let token = random_text(43);
        let ignores = body["bypassTwoFactor"].as_bool().unwrap_or(false);
        world
            .profile
            .access_tokens
            .push((name, Timestamp::now(), token.clone(), ignores));
        ok(json!({ "token": token }))
    })
}

async fn regenerate_access_token(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(refused) = no_access_tokens(false).or_else(|| second_check(world, &headers)) {
            return refused;
        }
        let name = body["tokenName"].as_str().unwrap_or("");
        let Some(found) = world
            .profile
            .access_tokens
            .iter_mut()
            .find(|token| token.0 == name)
        else {
            return typed_error("error-token-does-not-exists", "Token does not exist");
        };
        found.1 = Timestamp::now();
        found.2 = random_text(43);
        ok(json!({ "token": found.2 }))
    })
}

async fn remove_access_token(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(refused) = no_access_tokens(false).or_else(|| second_check(world, &headers)) {
            return refused;
        }
        let name = body["tokenName"].as_str().unwrap_or("");
        let before = world.profile.access_tokens.len();
        world.profile.access_tokens.retain(|token| token.0 != name);
        if world.profile.access_tokens.len() == before {
            return typed_error("error-token-does-not-exists", "Token does not exist");
        }
        ok(json!({}))
    })
}

/// 2FA by email: the tester's email is verified, so it may be turned on.
async fn enable_email_2fa(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        world.profile.email_2fa = true;
        ok(json!({}))
    })
}

async fn disable_email_2fa(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        if let Some(refused) = second_check(world, &headers) {
            return refused;
        }
        world.profile.email_2fa = false;
        ok(json!({}))
    })
}

async fn update_profile(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let data = &body["data"];
        let text = |key: &str| data[key].as_str().map(str::to_owned);
        if (text("email").is_some() || text("newPassword").is_some())
            && let Some(refused) = second_check(world, &headers)
        {
            return refused;
        }
        if let Some(username) = text("username") {
            if world.users[1..]
                .iter()
                .any(|user| user.username == username)
            {
                return error(
                    StatusCode::BAD_REQUEST,
                    "error-could-not-save-identity",
                    "Could not save user identity",
                );
            }
            world.users[0].username = username;
        }
        if let Some(name) = text("name") {
            world.users[0].name = name;
        }
        for (key, field) in [
            ("email", &mut world.profile.email),
            ("bio", &mut world.profile.bio),
            ("nickname", &mut world.profile.nickname),
        ] {
            if let Some(value) = data[key].as_str() {
                *field = value.to_owned();
            }
        }
        if text("newPassword").is_some() {
            println!(
                "a new password for {}: pretended (it stays {})",
                world::USERNAME,
                world::PASSWORD
            );
        }
        ok(json!({ "user": world.me_json() }))
    })
}

/// Settings anyone may read, without logging in; `_id` picks some
/// (comma-separated), as on servers since 7.0. Shaped like the real
/// server's: an admin-set name, and a logo and icon left as they came.
async fn public_settings(headers: HeaderMap, Query(params): Params) -> Response {
    let address = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .map(|host| format!("http://{host}"))
        .unwrap_or_default();
    let all = [
        ("Site_Name", json!("Pretend Chat")),
        ("Site_Url", json!(address)),
        (
            "Assets_logo",
            json!({ "defaultUrl": "images/logo/logo.svg" }),
        ),
        (
            "Assets_favicon",
            json!({ "defaultUrl": "images/logo/icon.svg" }),
        ),
        ("Accounts_PasswordReset", json!(world::password_reset())),
        ("Accounts_ShowFormLogin", json!(true)),
        ("Accounts_AllowUserProfileChange", json!(true)),
        ("Accounts_AllowRealNameChange", json!(true)),
        ("Accounts_AllowUsernameChange", json!(true)),
        ("Accounts_AllowEmailChange", json!(true)),
        ("Accounts_AllowPasswordChange", json!(true)),
        ("Accounts_AllowUserAvatarChange", json!(true)),
        ("Accounts_AllowDeleteOwnAccount", json!(false)),
        ("UserData_EnableDownload", json!(world::data_export())),
        (
            "Accounts_RegistrationForm",
            json!(match world::sign_up_mode().as_str() {
                "off" => "Disabled",
                "secret" => "Secret URL",
                _ => "Public",
            }),
        ),
        (
            "Accounts_RegistrationForm_LinkReplacementText",
            json!("New user registration is currently disabled"),
        ),
        ("Accounts_RequireNameForSignUp", json!(true)),
        ("Accounts_RequirePasswordConfirmation", json!(true)),
        (
            "Accounts_ManuallyApproveNewUsers",
            json!(world::sign_up_mode() == "approval"),
        ),
        (
            "Accounts_EmailVerification",
            json!(world::sign_up_mode() == "confirm-email"),
        ),
        (
            "Accounts_OAuth_Use_Modern_Flow",
            json!(world::single_sign_on() == "1"),
        ),
    ];
    let wanted: Option<Vec<&str>> = params.get("_id").map(|ids| ids.split(',').collect());
    let settings: Vec<Value> = all
        .iter()
        .filter(|(id, _)| wanted.as_ref().is_none_or(|wanted| wanted.contains(id)))
        .map(|(id, value)| json!({ "_id": id, "value": value }))
        .collect();
    let count = settings.len();
    ok(json!({ "settings": settings, "count": count, "offset": 0, "total": count }))
}

/// The single sign-on services, as 8.9 lists them (`DUMMY_SSO`): one
/// custom service, or none.
async fn login_services() -> Response {
    let services = if world::single_sign_on().is_empty() {
        json!([])
    } else {
        json!([{
            "_id": "dummy-sso", "service": "pretend", "custom": true,
            "buttonLabelText": "Log in with Pretend SSO", "buttonColor": "#7b3fe4",
            "buttonLabelColor": "#FFFFFF", "loginStyle": "redirect", "showButton": true,
        }])
    };
    ok(json!({ "services": services }))
}

/// Where the app sends the browser to log in with a service. The real
/// server goes through the provider and back to its web page, which opens
/// `rocketchat://auth?host=…&token=…&userId=…`; here a page with that link
/// stands in for all of it. With the old flow (`DUMMY_SSO=old`) the real
/// server has no such address: its web page answers, and never comes back.
async fn single_sign_on(
    State(world): State<Shared>,
    headers: HeaderMap,
    Path(service): Path<String>,
    Query(params): Params,
) -> Response {
    let modern = world::single_sign_on() == "1";
    if !modern || service != "pretend" {
        return (
            StatusCode::OK,
            Html("<p>The web client (no way back to the app).</p>"),
        )
            .into_response();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or("localhost");
    let mut world = world.lock().unwrap();
    let token = world.issue_token();
    let link = format!(
        "rocketchat://auth?host=http://{host}&token={token}&userId={}",
        world.me().id
    );
    println!(
        "single sign-on: {service} for {:?}; the page hands back a login",
        params.get("loginClient")
    );
    let page = format!(
        "<h1>Pretend SSO</h1><p><a href=\"{link}\">Log in as {} and go back to the app</a></p>",
        world::USERNAME
    );
    (StatusCode::OK, Html(page)).into_response()
}

/// A password reset: success for any address, known or not, as on a real
/// server (8.0), which doesn't say who has an account. Nothing is emailed.
async fn forgot_password(axum::Json(body): axum::Json<Value>) -> Response {
    let email = body["email"].as_str().unwrap_or_default();
    if email.is_empty() {
        // The real server's exact answers, which have no code, only the text.
        let body = json!({ "success": false, "error": "The 'email' param is required" });
        return (StatusCode::BAD_REQUEST, axum::Json(body)).into_response();
    }
    if !world::password_reset() {
        let body = json!({ "success": false, "error": "Password reset is not enabled" });
        return (StatusCode::BAD_REQUEST, axum::Json(body)).into_response();
    }
    println!("password reset asked for {email} (nothing is sent)");
    ok(json!({}))
}

/// 8.0's default password rules, once turned on, as `pw.getPolicy` gives them.
fn password_rules() -> Vec<Value> {
    if !world::password_rules() {
        return Vec::new();
    }
    vec![
        json!(["get-password-policy-minLength", { "minLength": 7 }]),
        json!(["get-password-policy-forbidRepeatingCharacters"]),
        json!(["get-password-policy-forbidRepeatingCharactersCount", { "forbidRepeatingCharactersCount": 3 }]),
        json!(["get-password-policy-mustContainAtLeastOneLowercase"]),
        json!(["get-password-policy-mustContainAtLeastOneUppercase"]),
        json!(["get-password-policy-mustContainAtLeastOneNumber"]),
        json!(["get-password-policy-mustContainAtLeastOneSpecialCharacter"]),
    ]
}

/// The rules a new password must follow; needs no login.
async fn password_policy() -> Response {
    ok(json!({ "enabled": world::password_rules(), "policy": password_rules() }))
}

/// Which of 8.0's default rules `password` breaks, as the real server names them.
fn broken_password_rules(password: &str) -> Vec<Value> {
    if !world::password_rules() {
        return Vec::new();
    }
    let mut longest_run = 0;
    let mut run = 0;
    let mut previous = None;
    for c in password.chars() {
        run = if previous == Some(c) { run + 1 } else { 1 };
        longest_run = longest_run.max(run);
        previous = Some(c);
    }
    let checks = [
        (
            password.encode_utf16().count() >= 7,
            "minLength",
            "The password does not meet the minimum length password policy.",
        ),
        (
            longest_run <= 3,
            "repeatingCharacters",
            "The password contains repeating characters which is against the password policy.",
        ),
        (
            password.chars().any(|c| c.is_ascii_lowercase()),
            "oneLowercase",
            "The password does not contain at least one lowercase character which is against the password policy.",
        ),
        (
            password.chars().any(|c| c.is_ascii_uppercase()),
            "oneUppercase",
            "The password does not contain at least one uppercase character which is against the password policy.",
        ),
        (
            password.chars().any(|c| c.is_ascii_digit()),
            "oneNumber",
            "The password does not contain at least one numerical character which is against the password policy.",
        ),
        (
            password.chars().any(|c| !c.is_ascii_alphanumeric()),
            "oneSpecial",
            "The password does not contain at least one special character which is against the password policy.",
        ),
    ];
    checks
        .into_iter()
        .filter(|(met, ..)| !met)
        .map(|(_, rule, message)| {
            json!({ "error": format!("error-password-policy-not-met-{rule}"), "message": message })
        })
        .collect()
}

/// Making an account, refused as 8.0 refuses it, in the same order.
async fn sign_up(State(world): State<Shared>, axum::Json(body): axum::Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    // 8.0's refusals: a sentence alone, or a sentence and a code.
    let refuse = |error: &str, code: Option<&str>| {
        let mut body = json!({ "success": false, "error": error });
        if let Some(code) = code {
            body["errorType"] = json!(code);
        }
        (StatusCode::BAD_REQUEST, axum::Json(body)).into_response()
    };
    let text = |key: &str| body[key].as_str().unwrap_or_default().to_owned();
    let (username, email, password) = (text("username"), text("email"), text("pass"));
    if body.get("secretURL").is_some() {
        return refuse(
            "must NOT have additional properties [invalid-params]",
            Some("invalid-params"),
        );
    }
    match world::sign_up_mode().as_str() {
        "off" => {
            return refuse(
                "User registration is disabled [error-user-registration-disabled]",
                Some("error-user-registration-disabled"),
            );
        }
        "secret" => {
            return refuse(
                "User registration is only allowed via Secret URL [error-user-registration-secret]",
                Some("error-user-registration-secret"),
            );
        }
        _ => {}
    }
    let (local, domain) = email.split_once('@').unwrap_or_default();
    if local.is_empty() || !domain.contains('.') {
        return refuse(
            &format!("Invalid email {email} [error-invalid-email]"),
            Some("error-invalid-email"),
        );
    }
    let valid_username = !username.is_empty()
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !valid_username {
        return refuse("The username provided is not valid", None);
    }
    let taken = world.users.iter().any(|user| user.username == username)
        || world
            .sign_ups
            .iter()
            .any(|account| account.username == username);
    if taken {
        return refuse("Username is already in use", None);
    }
    if world.sign_ups.iter().any(|account| account.email == email) {
        return refuse("Email already exists", None);
    }
    let broken = broken_password_rules(&password);
    if !broken.is_empty() {
        let body = json!({
            "success": false,
            "error": "The password provided does not meet the server's password policy.",
            "errorType": "error-password-policy-not-met",
            "details": broken,
        });
        return (StatusCode::BAD_REQUEST, axum::Json(body)).into_response();
    }

    let mode = world::sign_up_mode();
    let active = mode != "approval";
    println!(
        "{username} <{email}> signed up{}",
        match mode.as_str() {
            "approval" => ", awaiting an approval that never comes",
            "confirm-email" => ", with an address that never gets confirmed",
            _ => "",
        }
    );
    let id = world.new_id();
    world.sign_ups.push(world::SignedUp {
        username: username.clone(),
        email,
        password,
        active,
        confirmed: mode != "confirm-email",
    });
    ok(json!({ "user": {
        "_id": id, "type": "user", "status": "offline", "active": active,
        "inactiveReason": if active { Value::Null } else { json!("pending_approval") },
        "name": text("name"), "username": username, "__rooms": ["GENERAL"],
    }}))
}

/// Your own status.
async fn my_status(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        let me = world.me();
        ok(json!({ "_id": me.id, "status": me.status, "connectionStatus": "online" }))
    })
}

/// Sets your own status, and everyone hears, as with the `status` command.
async fn set_my_status(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let Some(status) = body["status"].as_str() else {
            return bad_request("The 'status' or 'message' param is required");
        };
        let me = world.me().username.clone();
        match world.set_status(&me, status) {
            Ok(_) => ok(json!({})),
            Err(problem) => bad_request(&problem),
        }
    })
}

async fn presence(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        let users: Vec<Value> = world
            .users
            .iter()
            // As the real server: only those who are around.
            .filter(|u| u.status != "offline")
            .map(|u| json!({ "_id": u.id, "username": u.username, "name": u.name, "status": u.status }))
            .collect();
        ok(json!({ "users": users, "full": true }))
    })
}

async fn subscriptions(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        let update: Vec<Value> = world
            .rooms
            .iter()
            .filter_map(|room| world.subscription_json(room, Dates::Iso))
            .collect();
        ok(json!({ "update": update, "remove": [] }))
    })
}

async fn rooms(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        // Only the rooms we're in, as on the real server.
        let update: Vec<Value> = world
            .rooms
            .iter()
            .filter(|room| world.memberships.contains_key(&room.id))
            .map(|room| world.room_json(room, Dates::Iso))
            .collect();
        ok(json!({ "update": update, "remove": [] }))
    })
}

async fn channels_history(state: State<Shared>, headers: HeaderMap, params: Params) -> Response {
    history(Kind::Channel, state, headers, params)
}

async fn groups_history(state: State<Shared>, headers: HeaderMap, params: Params) -> Response {
    history(Kind::Group, state, headers, params)
}

async fn dm_history(state: State<Shared>, headers: HeaderMap, params: Params) -> Response {
    history(Kind::Direct, state, headers, params)
}

/// `count` messages, newest first, sent before `latest` (if given).
fn history(
    kind: Kind,
    State(world): State<Shared>,
    headers: HeaderMap,
    Query(params): Params,
) -> Response {
    with_auth(&world, &headers, |world| {
        let Some(room) = params.get("roomId").and_then(|id| world.room(id)) else {
            return bad_request("The required \"roomId\" param is missing or wrong.");
        };
        if room.kind != kind {
            return error(
                StatusCode::BAD_REQUEST,
                "error-room-not-found",
                "The required \"roomId\" or \"roomName\" param provided does not match any room",
            );
        }
        let count: usize = params
            .get("count")
            .and_then(|c| c.parse().ok())
            .unwrap_or(20);
        let latest: Option<Timestamp> = params.get("latest").and_then(|t| t.parse().ok());
        let messages: Vec<Value> = room
            .messages
            .iter()
            .rev()
            // Thread replies only if they were also sent to the room.
            .filter(|m| m.thread_id.is_none() || m.also_in_room)
            // In milliseconds, as the real server keeps and sends times.
            .filter(|m| latest.is_none_or(|l| m.sent_at.as_millisecond() < l.as_millisecond()))
            .take(count)
            .map(|m| world.message_json(m, Dates::Iso))
            .collect();
        ok(json!({ "messages": messages }))
    })
}

/// Messages changed after `lastUpdate`. Deleting leaves an `rm`
/// placeholder here, so those come as updates and `deleted` stays empty.
/// A thread's replies, oldest first, without its first message: `count`
/// of them after skipping `offset`, and how many there are in all.
async fn thread_messages(
    State(world): State<Shared>,
    headers: HeaderMap,
    Query(params): Params,
) -> Response {
    with_auth(&world, &headers, |world| {
        let Some(thread_id) = params.get("tmid") else {
            return bad_request("The required \"tmid\" query param is missing.");
        };
        let Some(room) = world
            .rooms
            .iter()
            .find(|room| room.messages.iter().any(|m| &m.id == thread_id))
        else {
            return bad_request("No such thread");
        };
        let count: usize = params
            .get("count")
            .and_then(|c| c.parse().ok())
            .unwrap_or(50);
        let offset: usize = params
            .get("offset")
            .and_then(|o| o.parse().ok())
            .unwrap_or(0);
        let replies: Vec<_> = room
            .messages
            .iter()
            .filter(|m| m.thread_id.as_ref() == Some(thread_id))
            .collect();
        let messages: Vec<Value> = replies
            .iter()
            .skip(offset)
            .take(count)
            .map(|m| world.message_json(m, Dates::Iso))
            .collect();
        ok(json!({
            "messages": messages,
            "count": messages.len(),
            "offset": offset,
            "total": replies.len(),
        }))
    })
}

/// A room's messages that match `searchText` (see `world::Search`), newest
/// first: `count` of them after skipping `offset`. Deleted ones and system
/// messages aren't searched; thread replies are.
async fn search(
    State(world): State<Shared>,
    headers: HeaderMap,
    Query(params): Params,
) -> Response {
    with_auth(&world, &headers, |world| {
        let Some(room) = params.get("roomId").and_then(|id| world.room(id)) else {
            return bad_request("The required \"roomId\" param is missing or wrong.");
        };
        let Some(text) = params.get("searchText") else {
            return error(
                StatusCode::BAD_REQUEST,
                "error-searchText-param-not-provided",
                "The required \"searchText\" query param is missing. \
                 [error-searchText-param-not-provided]",
            );
        };
        let count: usize = params
            .get("count")
            .and_then(|c| c.parse().ok())
            .unwrap_or(20);
        let offset: usize = params
            .get("offset")
            .and_then(|o| o.parse().ok())
            .unwrap_or(0);
        let search = world::Search::new(text);
        let messages: Vec<Value> = room
            .messages
            .iter()
            .rev()
            .filter(|m| m.system.is_none() && search.matches(&m.text))
            .skip(offset)
            .take(count)
            .map(|m| world.message_json(m, Dates::Iso))
            .collect();
        ok(json!({ "messages": messages }))
    })
}

async fn sync_messages(
    State(world): State<Shared>,
    headers: HeaderMap,
    Query(params): Params,
) -> Response {
    with_auth(&world, &headers, |world| {
        let Some(room) = params.get("roomId").and_then(|id| world.room(id)) else {
            return bad_request("The required \"roomId\" query param is missing.");
        };
        let Some(since) = params
            .get("lastUpdate")
            .and_then(|t| t.parse::<Timestamp>().ok())
        else {
            return bad_request("The required \"lastUpdate\" query param is missing.");
        };
        let updated: Vec<Value> = room
            .messages
            .iter()
            // In milliseconds, as the real server keeps and sends times.
            .filter(|m| m.updated_at.as_millisecond() > since.as_millisecond())
            .map(|m| world.message_json(m, Dates::Iso))
            .collect();
        let cursor = json!({ "next": null, "previous": null });
        ok(json!({ "result": { "updated": updated, "deleted": [], "cursor": cursor } }))
    })
}

/// The directory: `type` is `channels` or `users`, `text` what's searched
/// for, `count` the most to send.
async fn directory(
    State(world): State<Shared>,
    headers: HeaderMap,
    Query(params): Params,
) -> Response {
    with_auth(&world, &headers, |world| {
        let text = params.get("text").map_or("", String::as_str);
        let count: usize = params
            .get("count")
            .and_then(|c| c.parse().ok())
            .unwrap_or(25);
        let found = match params.get("type").map(String::as_str) {
            Some("users") => world.directory_users(text),
            _ => world.directory_channels(text),
        };
        let total = found.len();
        let result: Vec<Value> = found.into_iter().take(count).collect();
        ok(json!({ "result": result, "count": result.len(), "offset": 0, "total": total }))
    })
}

async fn join_channel(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let room_id = body["roomId"].as_str().unwrap_or_default();
        if !world.join(room_id) {
            return error(
                StatusCode::BAD_REQUEST,
                "error-room-not-found",
                "The required \"roomId\" or \"roomName\" param provided does not match any channel",
            );
        }
        world.subscription_changed(room_id, "inserted");
        let room = world.room(room_id).unwrap();
        ok(json!({ "channel": world.room_json(room, Dates::Iso) }))
    })
}

/// Whether an invite can be used; no login needed. As 8.0: unknown ones
/// are just not valid.
async fn validate_invite(
    State(world): State<Shared>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let token = body["token"].as_str().unwrap_or_default();
    let valid = world.lock().unwrap().invited_room(token).is_some();
    ok(json!({ "valid": valid }))
}

/// Joins the invite's room (fine if already in it) and returns it.
async fn use_invite(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let token = body["token"].as_str().unwrap_or_default();
        let Some(room) = world.invited_room(token) else {
            return error(
                StatusCode::BAD_REQUEST,
                "error-invalid-token",
                "The invite token is invalid.",
            );
        };
        let (id, name, kind) = (room.id.clone(), room.name.clone(), room.kind.code());
        if !world.memberships.contains_key(&id) && world.join(&id) {
            println!("invite used: joined {name}");
            world.subscription_changed(&id, "inserted");
        }
        ok(json!({ "room": { "rid": id, "fname": name, "name": name, "t": kind } }))
    })
}

async fn dm_create(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let username = body["username"].as_str().unwrap_or_default();
        let Some(room_id) = world.direct_room(username) else {
            return error(
                StatusCode::BAD_REQUEST,
                "error-invalid-user",
                "Invalid user",
            );
        };
        world.subscription_changed(&room_id, "updated");
        let room = world.room(&room_id).unwrap();
        let mut json = world.room_json(room, Dates::Iso);
        json["rid"] = json!(room_id);
        ok(json!({ "room": json }))
    })
}

async fn send_message(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let room_id = body["message"]["rid"].as_str().unwrap_or_default();
        let text = body["message"]["msg"].as_str().unwrap_or_default();
        // The client may choose the ID, as the real server allows.
        let id = body["message"]["_id"].as_str();
        if !world.memberships.contains_key(room_id) {
            return error(StatusCode::BAD_REQUEST, "error-not-allowed", "Not allowed");
        }
        if let Some(id) = id
            && world.has_message(id)
        {
            // What the real server was seen to answer to an ID it already has.
            let body = json!({
                "success": false,
                "error": "Cannot read properties of undefined (reading 'starred')",
            });
            return (StatusCode::BAD_REQUEST, axum::Json(body)).into_response();
        }
        let Some(index) = world.send(room_id, id, text) else {
            return bad_request("No such room.");
        };
        world.message_changed(room_id, index);
        let message = &world.room(room_id).unwrap().messages[index];
        ok(json!({ "message": world.message_json(message, Dates::Iso) }))
    })
}

async fn update_message(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let room_id = body["roomId"].as_str().unwrap_or_default().to_owned();
        let message_id = body["msgId"].as_str().unwrap_or_default();
        let text = body["text"].as_str().unwrap_or_default();
        let Some(index) = own_message(world, &room_id, message_id) else {
            return error(
                StatusCode::BAD_REQUEST,
                "error-action-not-allowed",
                "Editing is not allowed",
            );
        };
        let now = Timestamp::now();
        let message = &mut world.room_mut(&room_id).unwrap().messages[index];
        message.text = text.to_owned();
        message.edited_at = Some(now);
        message.updated_at = now;
        world.message_changed(&room_id, index);
        let message = &world.room(&room_id).unwrap().messages[index];
        ok(json!({ "message": world.message_json(message, Dates::Iso) }))
    })
}

async fn delete_message(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let room_id = body["roomId"].as_str().unwrap_or_default().to_owned();
        let message_id = body["msgId"].as_str().unwrap_or_default();
        let Some(index) = own_message(world, &room_id, message_id) else {
            return error(
                StatusCode::BAD_REQUEST,
                "error-action-not-allowed",
                "Not allowed",
            );
        };
        // Like the real server: an `rm` placeholder stays, still marked edited.
        let now = Timestamp::now();
        let message = &mut world.room_mut(&room_id).unwrap().messages[index];
        message.text = String::new();
        message.system = Some("rm");
        message.edited_at = Some(now);
        message.updated_at = now;
        world.message_changed(&room_id, index);
        let message = &world.room(&room_id).unwrap().messages[index];
        let user = world.user_json(0);
        ok(json!({
            "_id": message.id,
            "ts": world::iso(now),
            "message": { "_id": message.id, "rid": room_id, "u": user },
        }))
    })
}

/// Reacts or takes it back. Like the real server, `emoji` or `reaction`
/// names it; without `shouldReact`, it toggles.
async fn react(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let message_id = body["messageId"].as_str().unwrap_or_default().to_owned();
        let emoji = body["emoji"]
            .as_str()
            .or(body["reaction"].as_str())
            .unwrap_or_default()
            .to_owned();
        let on = match body["shouldReact"].as_bool() {
            Some(on) => on,
            None => {
                let name = format!(":{}:", emoji.trim_matches(':'));
                !world.rooms.iter().any(|room| {
                    room.messages.iter().any(|m| {
                        m.id == message_id
                            && m.reactions
                                .iter()
                                .any(|(e, who)| *e == name && who.contains(&0))
                    })
                })
            }
        };
        match world.react(&message_id, &emoji, on) {
            Ok(()) => ok(json!({})),
            // As the probe saw it: a method's error, the sentence and code
            // together in `error`, no `message`.
            Err(why) => {
                let body = json!({
                    "success": false,
                    "error": format!("{why} [error-not-allowed]"),
                    "errorType": "error-not-allowed",
                });
                (StatusCode::BAD_REQUEST, axum::Json(body)).into_response()
            }
        }
    })
}

/// The index of our own, not yet deleted message in a room.
fn own_message(world: &World, room_id: &str, message_id: &str) -> Option<usize> {
    world
        .room(room_id)?
        .messages
        .iter()
        .position(|m| m.id == message_id && m.author == 0 && m.system != Some("rm"))
}

async fn mark_read(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let room_id = body["roomId"]
            .as_str()
            .or(body["rid"].as_str())
            .unwrap_or_default();
        if !world.memberships.contains_key(room_id) {
            return bad_request("must have required property 'roomId'");
        }
        world.mark_read(room_id);
        world.subscription_changed(room_id, "updated");
        ok(json!({}))
    })
}

// Avatars: no login needed, as on the real server. A square of one colour,
// picked from the name, so each user and room looks different but stable.

/// Step one of sending a file: keeps it, unsent, and says where it is.
async fn upload_media(
    State(world): State<Shared>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    mut form: axum::extract::Multipart,
) -> Response {
    // Read before taking the world: it's never held across an `await`.
    let mut file = None;
    while let Ok(Some(field)) = form.next_field().await {
        if field.name() != Some("file") {
            continue;
        }
        let name = field.file_name().unwrap_or("file").to_owned();
        let content_type = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_owned();
        let Ok(bytes) = field.bytes().await else {
            return bad_request("The file didn't arrive whole.");
        };
        file = Some((name, content_type, bytes.to_vec()));
    }
    with_auth(&world, &headers, |world| {
        let Some((name, content_type, bytes)) = file else {
            return bad_request("No file.");
        };
        if !world.memberships.contains_key(&room_id) {
            return error(StatusCode::BAD_REQUEST, "error-not-allowed", "Not allowed");
        }
        let id = world.new_id();
        let upload = world::Upload {
            room_id,
            name,
            content_type,
            bytes,
            sent: false,
        };
        let url = crate::files::uploaded(&id, &upload)["title_link"].clone();
        world.uploads.insert(id.clone(), upload);
        ok(json!({ "file": { "_id": id, "url": url } }))
    })
}

/// Step two: sends an uploaded file as a message, with its text.
async fn confirm_media(
    State(world): State<Shared>,
    Path((room_id, file_id)): Path<(String, String)>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let fits = world
            .uploads
            .get(&file_id)
            .is_some_and(|upload| upload.room_id == room_id && !upload.sent);
        if !fits {
            return error(StatusCode::BAD_REQUEST, "invalid-file", "Invalid file");
        }
        let text = body["msg"].as_str().unwrap_or_default();
        let Some(index) = world.send(&room_id, None, text) else {
            return bad_request("No such room.");
        };
        // A description is ignored, as the real server was seen to.
        if let Some(upload) = world.uploads.get_mut(&file_id) {
            upload.sent = true;
        }
        let thread_id = body["tmid"].as_str().map(str::to_owned);
        if let Some(room) = world.room_mut(&room_id) {
            let message = &mut room.messages[index];
            message.upload = Some(file_id);
            message.thread_id = thread_id;
        }
        world.message_changed(&room_id, index);
        let message = &world.room(&room_id).unwrap().messages[index];
        ok(json!({ "message": world.message_json(message, Dates::Iso) }))
    })
}

/// An attachment's file. Like the real server, it takes the login as
/// cookies (`rc_uid`, `rc_token`), not headers.
/// An export of your data: asked for once, ready 15 seconds later (the
/// real server takes a few minutes), then the same one each time.
async fn request_data_export(
    State(world): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    with_auth(&world, &headers, |world| {
        let full = query.get("fullExport").is_some_and(|value| value == "true");
        let kind = usize::from(full);
        let requested = world.profile.exports[kind].is_none();
        let asked = *world.profile.exports[kind].get_or_insert_with(Timestamp::now);
        let ready = Timestamp::now().duration_since(asked) >= SignedDuration::from_secs(15);
        ok(json!({
            "requested": requested,
            "exportOperation": {
                "status": if ready { "completed" } else { "pending" },
                "fullExport": full,
            },
            "url": ready.then(|| format!("/data-export/dummy-{}", if full { "json" } else { "html" })),
            "pendingOperationsBeforeMyRequest": 0,
        }))
    })
}

/// An export's zip, with your login (headers or cookies, as the real one):
/// empty, as a dummy's is.
async fn data_export_file(
    State(world): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let world = world.lock().unwrap();
    let cookies: HashMap<&str, &str> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .collect();
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let user = header("x-user-id").or(cookies.get("rc_uid").copied());
    let token = header("x-auth-token").or(cookies.get("rc_token").copied());
    let logged_in =
        user == Some(world.me().id.as_str()) && token.is_some_and(|token| world.token_works(token));
    if !logged_in {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !matches!(id.as_str(), "dummy-html" | "dummy-json") {
        return StatusCode::NOT_FOUND.into_response();
    }
    // An empty zip: just its end record.
    let mut zip = b"PK\x05\x06".to_vec();
    zip.resize(22, 0);
    ([(header::CONTENT_TYPE, "application/zip")], zip).into_response()
}

async fn file_upload(
    State(world): State<Shared>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let cookies: HashMap<&str, &str> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .collect();
    {
        let world = world.lock().unwrap();
        let logged_in = cookies.get("rc_uid") == Some(&world.me().id.as_str())
            && cookies
                .get("rc_token")
                .is_some_and(|token| world.token_works(token));
        if !logged_in {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    // The thumbnail of a picture the user sent, made as it's asked for.
    if let Some(original) = id.strip_suffix("-thumb")
        && let Some(upload) = world.lock().unwrap().uploads.get(original)
    {
        return match crate::files::shrunk(&upload.bytes) {
            Some(bytes) => ([(header::CONTENT_TYPE, "image/png")], bytes).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    // Something the user sent, or something made up.
    if let Some(upload) = world.lock().unwrap().uploads.get(&id) {
        return (
            [(header::CONTENT_TYPE, upload.content_type.clone())],
            upload.bytes.clone(),
        )
            .into_response();
    }
    match crate::files::file(&id, &name) {
        Some((content_type, bytes)) => {
            ([(header::CONTENT_TYPE, content_type)], bytes).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn custom_emoji_list() -> Response {
    axum::Json(crate::markup::custom_emoji_json()).into_response()
}

/// A custom emoji's picture: a coloured circle, 64 px.
async fn custom_emoji_picture(Path(file): Path<String>) -> Response {
    let name = file.strip_suffix(".png").unwrap_or(&file);
    let Some((_, _, colour)) = crate::markup::CUSTOM_EMOJI
        .iter()
        .find(|(n, ..)| *n == name)
    else {
        return not_found().await;
    };
    let size = 64u32;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - 31.5, y as f32 - 31.5);
            let inside = dx * dx + dy * dy <= 30.0 * 30.0;
            pixels.extend_from_slice(&[
                colour[0],
                colour[1],
                colour[2],
                if inside { 255 } else { 0 },
            ]);
        }
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(Cursor::new(&mut png), size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    match encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&pixels))
    {
        Ok(()) => ([(header::CONTENT_TYPE, "image/png")], png).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The app's social preview picture, for the repository link's preview.
async fn og_image() -> Response {
    let picture = include_bytes!("../../assets/og-image.png");
    ([(header::CONTENT_TYPE, "image/png")], picture.as_slice()).into_response()
}

async fn user_avatar(
    State(world): State<Shared>,
    Path(username): Path<String>,
    params: Params,
) -> Response {
    // The tester's own picture, if they set one.
    {
        let world = world.lock().unwrap();
        if username == world.me().username
            && let Some((content_type, bytes)) = &world.profile.avatar
        {
            return (
                [(header::CONTENT_TYPE, content_type.clone())],
                bytes.clone(),
            )
                .into_response();
        }
    }
    avatar(&username, params)
}

/// Sets the tester's picture: an `image` file, as multipart; or, as JSON,
/// an `avatarUrl`, which the dummy can't fetch and refuses as the real
/// server refuses one it can't (or mayn't) reach.
async fn set_avatar(
    State(world): State<Shared>,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Response {
    use axum::extract::FromRequest as _;
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|kind| kind.starts_with("application/json"));
    if json {
        return with_auth(&world, &headers, |_| {
            error(
                StatusCode::BAD_REQUEST,
                "error-avatar-invalid-url",
                "Invalid avatar URL (the dummy fetches nothing)",
            )
        });
    }
    let Ok(mut form) = axum::extract::Multipart::from_request(request, &()).await else {
        return bad_request("Expected an image, as multipart.");
    };
    let mut image = None;
    while let Ok(Some(field)) = form.next_field().await {
        if field.name() != Some("image") {
            continue;
        }
        let content_type = field.content_type().unwrap_or("image/png").to_owned();
        let Ok(bytes) = field.bytes().await else {
            return bad_request("The image didn't arrive whole.");
        };
        image = Some((content_type, bytes.to_vec()));
    }
    with_auth(&world, &headers, |world| {
        let Some((content_type, bytes)) = image else {
            return bad_request("No image.");
        };
        // As the real server: a file it can't read as a picture is refused.
        if image::guess_format(&bytes).is_err() {
            return error(
                StatusCode::BAD_REQUEST,
                "ufs: cannot upload file",
                "Error: Input file contains unsupported image format",
            );
        }
        println!(
            "{} has a new picture ({} bytes)",
            world::USERNAME,
            bytes.len()
        );
        world.profile.avatar = Some((content_type, bytes));
        world.profile.avatar_changes += 1;
        ok(json!({}))
    })
}

async fn reset_avatar(State(world): State<Shared>, headers: HeaderMap) -> Response {
    with_auth(&world, &headers, |world| {
        world.profile.avatar = None;
        world.profile.avatar_changes += 1;
        ok(json!({}))
    })
}

async fn room_avatar(Path(room_id): Path<String>, params: Params) -> Response {
    avatar(&room_id, params)
}

fn avatar(subject: &str, Query(params): Params) -> Response {
    // The demo's person has a real picture.
    if subject.starts_with(world::DEMO_PERSON) {
        let picture = include_bytes!("demo-pfp.webp");
        return ([(header::CONTENT_TYPE, "image/webp")], picture.as_slice()).into_response();
    }
    let size: u32 = params
        .get("size")
        .and_then(|s| s.parse().ok())
        .unwrap_or(200)
        .clamp(1, 512);
    let hash = subject.bytes().fold(0x811C_9DC5_u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    let [r, g, b, _] = hash.to_le_bytes();
    // Mid-tone colours: readable in light and dark themes.
    let colour = [64 + r / 2, 64 + g / 2, 64 + b / 2];

    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(Cursor::new(&mut png), size, size);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let pixels = colour.repeat((size * size) as usize);
    let written = encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&pixels));
    match written {
        Ok(()) => ([(header::CONTENT_TYPE, "image/png")], png).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Not found", "Not found")
}
