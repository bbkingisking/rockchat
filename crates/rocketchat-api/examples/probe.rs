//! Probe: run the library against a real Rocket.Chat server and print what comes back.
//!
//! Run from the workspace root:
//!     cargo run -p rocketchat-api --example probe
//!
//! Environment (the same names rcterm used):
//! - RC_URL: the server, e.g. https://chat.example.com. Asked for if not set.
//! - RC_USER and RC_PAT: your user ID and a personal access token (Rocket.Chat:
//!   Account → Personal Access Tokens). With both set, no login is needed.
//!   Otherwise the probe asks for username, password and 2FA code, and logs that
//!   session out at the end. A token is never logged out: that would delete it.
//! - RC_WRITE=1: also check sending, editing, reacting and deleting. This only touches
//!   your own note-to-self DM, and deletes what it sent. Without it, the probe
//!   changes nothing on the server.
//! - RC_EXPORT=1: also ask for an export of your data (HTML), print how far
//!   the server got, and if it's ready, download it (size only). Asking makes
//!   the server prepare one (at most once a day) and email you a link.
//! - RC_REALTIME=1: also open the realtime websocket, log in, and listen to
//!   room-list and status changes for 40 seconds (or RC_LISTEN seconds). Read-only. Prints what kind of event
//!   arrived, not its content. With RC_WRITE=1 too: instead of waiting, it
//!   subscribes to your note-to-self DM and sends, edits and deletes a message
//!   there over REST, to show each change arriving over the websocket.
//! - RC_TRUST: the SHA-256 fingerprint of a certificate to trust although the
//!   system doesn't (e.g. a self-signed one). If the server's certificate is
//!   refused, the probe prints its fingerprint and why, and stops.
//! - RC_CLIENT_CERT: a client certificate and its key, a PEM or PKCS#12 file,
//!   for servers that ask for one (mutual TLS); RC_CLIENT_CERT_PASSWORD if it
//!   needs one. If the server asks and none is given, the probe says so.
//!
//! The password and tokens are never printed.

use std::collections::HashMap;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use jiff::SignedDuration;
use rocketchat_api::attachment::{Attachment, FileMessage};
use rocketchat_api::auth::{Credentials, LoginData, LoginRequest, SignUpRequest};
use rocketchat_api::avatar::AvatarOf;
use rocketchat_api::error::ApiErrorKind;
use rocketchat_api::markup;
use rocketchat_api::message::{self, Message};
use rocketchat_api::realtime::Event;
use rocketchat_api::room::{Room, RoomKind, Subscription};
use rocketchat_api::server::LoginClient;
use rocketchat_api::tls::{ClientIdentity, Fingerprint};
use rocketchat_api::user::{ProfileChanges, UserStatus};
use rocketchat_api::{Client, Error, Events, Realtime, Session};

// Starts a tokio runtime and runs `main` on it: the library needs one.
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = match std::env::var("RC_URL") {
        Ok(url) => url,
        Err(_) => prompt("Server URL")?,
    };
    let trusted = std::env::var("RC_TRUST")
        .ok()
        .map(|text| Fingerprint::parse(&text).ok_or("RC_TRUST isn't a SHA-256 fingerprint"))
        .transpose()?;
    let identity = match std::env::var("RC_CLIENT_CERT") {
        Ok(path) => {
            let password = std::env::var("RC_CLIENT_CERT_PASSWORD").ok();
            let identity = ClientIdentity::read(&std::fs::read(&path)?, password.as_deref())
                .map_err(|error| format!("RC_CLIENT_CERT: {error}"))?;
            println!("Client certificate: {}", identity.subject());
            Some(identity)
        }
        Err(_) => None,
    };
    let client = Client::with_certificates(server, trusted, identity.as_ref())?;
    match client.server_info().await {
        Ok(info) => println!("GET /api/info → Rocket.Chat {}", info.version),
        Err(error) => {
            println!("GET /api/info → {}", describe(&error));
            if let Some(certificate) = client.untrusted_certificate() {
                println!(
                    "The server's certificate isn't trusted: {}.\n\
                     Its SHA-256 fingerprint: {}\n\
                     To trust it anyway, check that's the server's, then set RC_TRUST to it.",
                    certificate.reason, certificate.fingerprint
                );
            }
            if client.client_certificate_requested() {
                println!(
                    "The server asked for a client certificate{}. Set RC_CLIENT_CERT to one.",
                    if identity.is_some() {
                        " and refused this one"
                    } else {
                        ""
                    }
                );
            }
            return Ok(());
        }
    }

    // A personal access token if there is one; otherwise a temporary password login.
    let (session, temporary) = match (std::env::var("RC_USER"), std::env::var("RC_PAT")) {
        (Ok(user_id), Ok(auth_token)) => {
            println!("Using the personal access token in RC_PAT.");
            let credentials = Credentials {
                user_id,
                auth_token,
            };
            (client.session(credentials), false)
        }
        _ => {
            println!("RC_USER and RC_PAT aren't set: logging in with a password.");
            let user = prompt("Username or email")?;
            let password = rpassword::prompt_password("Password: ")?;
            let Some(login) = password_login(&client, &user, &password).await? else {
                return Ok(());
            };
            (client.session(login.credentials()), true)
        }
    };

    run_checks(&session).await;

    if temporary {
        session.logout().await?;
        println!("\nLogged out the temporary session.");
    }
    Ok(())
}

/// What the probe currently looks at. Add new checks here.
async fn run_checks(session: &Session) {
    println!();
    let me = match session.me().await {
        Ok(user) => user,
        Err(error) => {
            println!("GET /api/v1/me → {}", describe(&error));
            return;
        }
    };
    println!("GET /api/v1/me → @{}", me.username);

    // The room list: a summary, so names don't have to be pasted anywhere.
    match session.subscriptions().await {
        Ok(rooms) => {
            let count = |kind| rooms.iter().filter(|r| r.kind == kind).count();
            println!(
                "GET /api/v1/subscriptions.get → {} rooms: {} channels, {} groups, \
                 {} direct, {} livechat, {} unknown kind; {} hidden, {} favorite, {} unread, {} alert",
                rooms.len(),
                count(RoomKind::Channel),
                count(RoomKind::Group),
                count(RoomKind::Direct),
                count(RoomKind::Livechat),
                count(RoomKind::Unknown),
                rooms.iter().filter(|r| !r.open).count(),
                rooms.iter().filter(|r| r.favorite).count(),
                rooms.iter().filter(|r| r.unread > 0).count(),
                rooms.iter().filter(|r| r.alert).count(),
            );

            check_activity(session, &rooms, &me.id).await;

            // One group's and one DM's latest messages, as a summary: what kinds
            // of messages there are, not what they say.
            for kind in [RoomKind::Group, RoomKind::Direct] {
                if let Some(room) = rooms.iter().find(|r| r.kind == kind && r.open) {
                    check_history(session, &room.room_id, kind).await;
                }
            }
            if let Some(room) = rooms.iter().find(|r| r.kind == RoomKind::Group && r.open) {
                check_search(session, &room.room_id, room.kind).await;
            }
        }
        Err(error) => println!("GET /api/v1/subscriptions.get → {}", describe(&error)),
    }

    let group = match session.subscriptions().await {
        Ok(rooms) => rooms.into_iter().find(|r| r.kind == RoomKind::Group),
        Err(_) => None,
    };
    check_avatars(session, &me.username, group.as_ref()).await;
    check_presence(session).await;
    check_my_status(session).await;
    check_profile(session).await;
    check_custom_emojis(session).await;
    check_directory(session, &me.username).await;
    check_public_settings(session.client()).await;
    check_login_options(session.client()).await;
    check_invites(session).await;

    if std::env::var("RC_EXPORT").as_deref() == Ok("1") {
        check_data_export(session).await;
    }
    let write = std::env::var("RC_WRITE").as_deref() == Ok("1");
    let realtime = std::env::var("RC_REALTIME").as_deref() == Ok("1");
    match (write, realtime) {
        (true, false) => check_writes(session, &me.username).await,
        // The realtime check does the writes itself, watching them arrive.
        (_, true) => check_realtime(session, &me.username, write).await,
        (false, false) => {}
    }
}

/// An export of your data (HTML): asked for, and downloaded if it's ready.
async fn check_data_export(session: &Session) {
    let export = match session.request_data_export(false).await {
        Ok(export) => export,
        Err(error) => {
            println!(
                "GET /api/v1/users.requestDataDownload → {}",
                describe(&error)
            );
            return;
        }
    };
    println!(
        "GET /api/v1/users.requestDataDownload → {}, {}",
        if export.new {
            "requested now"
        } else {
            "asked before"
        },
        export.status
    );
    let Some(path) = export.path else {
        return;
    };
    match session.download_path(&path).await {
        Ok(download) => println!(
            "GET {path} → {} bytes, {}",
            download.bytes.len(),
            if download.bytes.starts_with(b"PK") {
                "a zip"
            } else {
                "not a zip"
            }
        ),
        Err(error) => println!("GET {path} → {}", describe(&error)),
    }
}

/// The directory: channels and people anyone can find. Counts and yes/no
/// only; and whether a channel you're not in can be read before joining
/// (the app's preview). Joins nothing: others would see that.
async fn check_directory(session: &Session, my_username: &str) {
    let mine: Vec<String> = match session.subscriptions().await {
        Ok(rooms) => rooms.into_iter().map(|room| room.room_id).collect(),
        Err(_) => Vec::new(),
    };
    let channels = match session.find_channels("", 50).await {
        Ok(channels) => channels,
        Err(error) => {
            println!("GET /api/v1/directory (channels) → {}", describe(&error));
            return;
        }
    };
    let counts: Vec<u32> = channels.iter().filter_map(|c| c.member_count).collect();
    println!(
        "GET /api/v1/directory (channels) → {}: {} public, {} other kinds; {} with a topic, {} with a member count (most members first: {}); {} you're in",
        channels.len(),
        channels
            .iter()
            .filter(|c| c.kind == RoomKind::Channel)
            .count(),
        channels
            .iter()
            .filter(|c| c.kind != RoomKind::Channel)
            .count(),
        channels
            .iter()
            .filter(|c| c.topic.as_deref().is_some_and(|t| !t.is_empty()))
            .count(),
        counts.len(),
        counts.windows(2).all(|pair| pair[0] >= pair[1]),
        channels.iter().filter(|c| mine.contains(&c.id)).count(),
    );
    if let Some(first) = channels.first() {
        let text: String = first.name.chars().take(3).collect();
        match session.find_channels(&text, 50).await {
            Ok(found) => println!(
                "  searching 3 letters of one → {}; all of them match: {}",
                found.len(),
                found.iter().all(|c| {
                    c.name.to_lowercase().contains(&text.to_lowercase())
                        || c.display_name()
                            .to_lowercase()
                            .contains(&text.to_lowercase())
                })
            ),
            Err(error) => println!("  searching → {}", describe(&error)),
        }
    }
    match channels
        .iter()
        .find(|c| c.kind == RoomKind::Channel && !mine.contains(&c.id))
    {
        Some(outside) => match session
            .history(&outside.id, RoomKind::Channel, 5, None)
            .await
        {
            Ok(messages) => println!(
                "  history of a channel you're not in → {} messages (readable before joining)",
                messages.len()
            ),
            Err(error) => println!(
                "  history of a channel you're not in → {}",
                describe(&error)
            ),
        },
        None => println!("  no public channel you're not in, to try reading"),
    }
    let text: String = my_username.chars().take(4).collect();
    match session.find_users(&text, 50).await {
        Ok(people) => println!(
            "GET /api/v1/directory (users) → {} for 4 letters of your username; you among them: {}; {} with a display name",
            people.len(),
            people.iter().any(|p| p.username == my_username),
            people.iter().filter(|p| p.name.is_some()).count(),
        ),
        Err(error) => println!("GET /api/v1/directory (users) → {}", describe(&error)),
    }
}

/// Everyone's statuses, as counts: who is online is nobody else's business.
/// The server's name, address, logo and icon, as anyone can read them.
async fn check_public_settings(client: &Client) {
    let ids = ["Site_Name", "Site_Url", "Assets_logo", "Assets_favicon"];
    match client.public_settings(&ids).await {
        Ok(settings) => {
            println!(
                "GET /api/v1/settings.public → {} of {} asked for",
                settings.len(),
                ids.len()
            );
            for setting in settings {
                println!("  {} = {}", setting.id, setting.value);
            }
        }
        Err(error) => println!("GET /api/v1/settings.public → {}", describe(&error)),
    }
}

/// What a login screen would offer, the password rules, and the two
/// requests behind "forgot password" and "sign up", made so they can't do
/// anything: a reset for an address nobody can have (`.invalid` never
/// exists), so no email goes anywhere, and a sign-up with an address that
/// isn't one, which the server refuses before making an account.
async fn check_login_options(client: &Client) {
    let options = match client.login_options().await {
        Ok(options) => {
            println!("login options → {options:?}");
            Some(options)
        }
        Err(error) => {
            println!("login options → {}", describe(&error));
            None
        }
    };
    // Single sign-on: which services, and whether they can log an app in.
    // Only reads; the browser part needs a person.
    match client.login_services().await {
        Ok(services) => {
            println!("GET /api/v1/settings.oauth → {} services", services.len());
            for service in &services {
                println!(
                    "  {} ({:?}) → {}",
                    service.label,
                    service.service,
                    client.single_sign_on_url(&service.service, LoginClient::Desktop)
                );
            }
            if let (Some(options), Ok(info), false) =
                (&options, client.server_info().await, services.is_empty())
            {
                println!(
                    "  reaches apps (version {}, modern flow {:?}): {}",
                    info.version,
                    options.oauth_modern_flow,
                    options.single_sign_on_reaches_apps(&info.version)
                );
            }
        }
        Err(error) => println!("GET /api/v1/settings.oauth → {}", describe(&error)),
    }
    match client.password_policy().await {
        Ok(policy) => println!("GET /api/v1/pw.getPolicy → {:?}", policy.rules),
        Err(error) => println!("GET /api/v1/pw.getPolicy → {}", describe(&error)),
    }
    match client.forgot_password("nobody@example.invalid").await {
        Ok(()) => println!("POST /api/v1/users.forgotPassword → ok"),
        Err(error) => println!("POST /api/v1/users.forgotPassword → {}", describe(&error)),
    }
    let request = SignUpRequest {
        username: "rockchat-probe".into(),
        email: "not-an-email-address".into(),
        password: "not-used".into(),
        name: String::new(),
        reason: None,
    };
    match client.sign_up(&request).await {
        Ok(user) => println!(
            "POST /api/v1/users.register → MADE AN ACCOUNT, @{}: delete it",
            user.username
        ),
        Err(Error::Api(api)) => {
            println!(
                "POST /api/v1/users.register → refused as it should be: {}",
                api.code()
            )
        }
        Err(error) => println!("POST /api/v1/users.register → {}", describe(&error)),
    }
}

/// With a made-up invite, so nothing is ever joined: the check says it's
/// not valid, and using it is refused.
async fn check_invites(session: &Session) {
    const TOKEN: &str = "rockchat-probe-no-such-invite";
    match session.client().check_invite(TOKEN).await {
        Ok(valid) => {
            println!("POST /api/v1/validateInviteToken → valid: {valid} (should be false)")
        }
        Err(error) => println!("POST /api/v1/validateInviteToken → {}", describe(&error)),
    }
    match session.use_invite(TOKEN).await {
        Ok(room) => println!(
            "POST /api/v1/useInviteToken → JOINED {}: it shouldn't have",
            room.name
        ),
        Err(Error::Api(api)) => {
            println!(
                "POST /api/v1/useInviteToken → refused as it should be: {}",
                api.code()
            )
        }
        Err(error) => println!("POST /api/v1/useInviteToken → {}", describe(&error)),
    }
}

async fn check_my_status(session: &Session) {
    match session.my_status().await {
        Ok(status) => println!("GET /api/v1/users.getStatus → {status:?}"),
        Err(error) => println!("GET /api/v1/users.getStatus → {}", describe(&error)),
    }
}

/// Your profile and what the server lets you change: yes/no only, no
/// names or addresses.
async fn check_profile(session: &Session) {
    let app_two_factor = match session.profile().await {
        Ok(profile) => {
            println!(
                "GET /api/v1/me (profile) → name {}, email {} ({}), bio {}, nickname {}; \
             password {}; 2FA by app {}, by email {}",
                yes_no(profile.name.is_some()),
                yes_no(profile.email.is_some()),
                if profile.email.as_ref().is_some_and(|e| e.verified) {
                    "verified"
                } else {
                    "not verified"
                },
                yes_no(profile.bio.is_some()),
                yes_no(profile.nickname.is_some()),
                yes_no(profile.has_password),
                yes_no(profile.two_factor_app),
                yes_no(profile.two_factor_email),
            );
            profile.two_factor_app
        }
        Err(error) => {
            println!("GET /api/v1/me (profile) → {}", describe(&error));
            false
        }
    };
    // Only read: turning 2FA on or off is never probed.
    if app_two_factor {
        match session.backup_codes_left().await {
            Ok(left) => println!("GET /api/v1/users.totpCodesRemaining → {left} backup codes left"),
            Err(error) => println!(
                "GET /api/v1/users.totpCodesRemaining → {}",
                describe(&error)
            ),
        }
    }
    // Only read: making or removing tokens is never probed.
    match session.access_tokens().await {
        Ok(tokens) => println!(
            "GET /api/v1/users.getPersonalAccessTokens → {} tokens",
            tokens.len()
        ),
        Err(error) => println!(
            "GET /api/v1/users.getPersonalAccessTokens → {}",
            describe(&error)
        ),
    }
    match session.roles().await {
        Ok(roles) => {
            let required: Vec<_> = roles
                .iter()
                .filter(|role| role.requires_two_factor)
                .map(|role| role.name.as_str())
                .collect();
            println!(
                "GET /api/v1/roles.list → {} roles; 2FA required by: {}",
                roles.len(),
                if required.is_empty() {
                    "none".to_owned()
                } else {
                    required.join(", ")
                }
            );
        }
        Err(error) => println!("GET /api/v1/roles.list → {}", describe(&error)),
    }
    match session.client().account_options().await {
        Ok(options) => println!("account options → {options:?}"),
        Err(error) => println!("account options → {}", describe(&error)),
    }
}

/// Sets your nickname to what it already is: accepted, and nothing changes.
/// Never the email or password, which may email you a 2FA code.
async fn check_update_profile(session: &Session) {
    let Ok(profile) = session.profile().await else {
        return;
    };
    let changes = ProfileChanges {
        nickname: Some(profile.nickname.unwrap_or_default()),
        ..Default::default()
    };
    match session.update_profile(&changes, None).await {
        Ok(_) => println!("set your nickname to what it is → ok"),
        Err(error) => println!("set your nickname to what it is → {}", describe(&error)),
    }
}

/// Asks for a picture from an address on this machine: servers refuse
/// those (they won't fetch from private networks), so your picture stays.
async fn check_avatar_refused(session: &Session) {
    match session
        .set_avatar_url("http://127.0.0.1/rockchat-probe.png")
        .await
    {
        Ok(()) => println!("POST /api/v1/users.setAvatar (a local URL) → accepted?!"),
        Err(error) => println!(
            "POST /api/v1/users.setAvatar (a local URL) → refused as it should be: {}",
            match &error {
                Error::Api(api) => api.code().to_owned(),
                other => other.to_string(),
            }
        ),
    }
}

/// Sets your status to what it already is: accepted, and nothing changes
/// for anyone watching.
async fn check_set_status(session: &Session) {
    let status = match session.my_status().await {
        Ok(UserStatus::Unknown) | Err(_) => return,
        Ok(status) => status,
    };
    match session.set_status(status).await {
        Ok(()) => println!("set your status to {status:?} again → ok"),
        Err(error) => println!("set your status to {status:?} again → {}", describe(&error)),
    }
}

async fn check_presence(session: &Session) {
    match session.presence().await {
        Ok(users) => {
            let count = |status| users.iter().filter(|u| u.status == status).count();
            println!(
                "GET /api/v1/users.presence → {} users: {} online, {} away, {} busy, \
                 {} offline, {} unknown status",
                users.len(),
                count(UserStatus::Online),
                count(UserStatus::Away),
                count(UserStatus::Busy),
                count(UserStatus::Offline),
                count(UserStatus::Unknown),
            );
        }
        Err(error) => println!("GET /api/v1/users.presence → {}", describe(&error)),
    }
}

/// Your avatar and a group's, logged in; and yours without logging in, to see
/// whether this server lets anyone fetch avatars.
async fn check_avatars(session: &Session, username: &str, group: Option<&Subscription>) {
    let mut subjects = vec![("your avatar", AvatarOf::User(username))];
    if let Some(group) = group {
        subjects.push(("a group's avatar", AvatarOf::Room(&group.room_id)));
    }
    for (label, of) in subjects {
        match session.avatar(of, 64).await {
            Ok(avatar) => println!(
                "{label} → {} bytes, {}, PNG data: {}",
                avatar.bytes.len(),
                avatar.content_type.as_deref().unwrap_or("no content type"),
                avatar.bytes.starts_with(b"\x89PNG"),
            ),
            Err(error) => println!("{label} → {}", describe(&error)),
        }
    }

    let url = session.client().avatar_url(AvatarOf::User(username), 64);
    match reqwest::get(&url).await {
        Ok(response) => println!(
            "your avatar, not logged in → HTTP {}, {}",
            response.status(),
            response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("no content type"),
        ),
        Err(error) => println!("your avatar, not logged in → {error}"),
    }
}

/// When the user last read a room, per the server.
async fn last_seen(session: &Session, room_id: &str) -> String {
    match session.subscriptions().await {
        Ok(rooms) => match rooms.iter().find(|r| r.room_id == room_id) {
            Some(room) => room
                .last_seen
                .map(|t| t.to_string())
                .unwrap_or("never".into()),
            None => "(room not in subscriptions)".into(),
        },
        Err(error) => describe(&error),
    }
}

/// Connects over the websocket, watches events, and tries a bad token.
async fn check_realtime(session: &Session, username: &str, write: bool) {
    println!();
    let started = Instant::now();
    let (realtime, events) = match Realtime::connect(session).await {
        Ok(connection) => connection,
        Err(error) => {
            println!("realtime connect → {}", describe(&error));
            return;
        }
    };
    println!(
        "realtime connect → logged in after {:?}, same user as REST: {}",
        started.elapsed(),
        realtime.user_id() == session.credentials().user_id
    );
    match realtime.subscribe_room_list().await {
        Ok(()) => println!("subscribe to room list → ok"),
        Err(error) => println!("subscribe to room list → {}", describe(&error)),
    }
    match realtime.subscribe_presence().await {
        Ok(()) => println!("subscribe to presence → ok"),
        Err(error) => println!("subscribe to presence → {}", describe(&error)),
    }
    match realtime.subscribe_notifications().await {
        Ok(()) => println!("subscribe to notifications → ok"),
        Err(error) => println!("subscribe to notifications → {}", describe(&error)),
    }

    let room = if write {
        match session.direct_room(username).await {
            Ok(room) => Some(room),
            Err(error) => {
                println!("note-to-self room → {}", describe(&error));
                None
            }
        }
    } else {
        None
    };
    if let Some(room) = &room {
        match realtime.subscribe_room(&room.id).await {
            Ok(()) => println!("subscribe to note-to-self room → ok"),
            Err(error) => println!("subscribe to note-to-self room → {}", describe(&error)),
        }
    }

    // Print events as they come, while this task makes changes (or waits).
    let own_room = room.as_ref().map(|room| room.id.clone());
    let printer = tokio::spawn(print_events(events, started, own_room));

    match &room {
        Some(room) => {
            let step = Duration::from_secs(1);
            println!("  {:>5.1?} REST: send", started.elapsed());
            match session.send(&room.id, "rockchat realtime test").await {
                Ok(sent) => {
                    tokio::time::sleep(step).await;
                    println!("  {:>5.1?} REST: edit", started.elapsed());
                    if let Err(error) = session
                        .edit(&room.id, &sent.id, "rockchat realtime test (edited)")
                        .await
                    {
                        println!("  edit → {}", describe(&error));
                    }
                    tokio::time::sleep(step).await;
                    println!("  {:>5.1?} REST: delete", started.elapsed());
                    if let Err(error) = session.delete(&room.id, &sent.id).await {
                        println!("  delete → {}", describe(&error));
                    }
                }
                Err(error) => println!("  send → {}", describe(&error)),
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            realtime.unsubscribe_room(&room.id);
        }
        None => {
            let seconds = std::env::var("RC_LISTEN")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(40);
            println!("listening for {seconds}s...");
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        }
    }
    // The last handle: dropping it closes the connection, which ends the printer.
    drop(realtime);
    _ = printer.await;
    println!("closed");

    // A made-up token, to see how the server refuses it.
    let bad = session.client().session(Credentials {
        user_id: session.credentials().user_id.clone(),
        auth_token: "not-a-real-token".into(),
    });
    match Realtime::connect(&bad).await {
        Ok(_) => println!("realtime with a bad token → logged in?!"),
        Err(error) => println!(
            "realtime with a bad token → {}; is_logged_out: {}",
            describe(&error),
            error.is_logged_out()
        ),
    }
}

/// Prints each event's kind. Content only for the probe's own room, whose
/// messages are the probe's own.
async fn print_events(mut events: Events, started: Instant, own_room: Option<String>) {
    let own = |room_id: &str| own_room.as_deref() == Some(room_id);
    while let Some(event) = events.next().await {
        let at = started.elapsed();
        match event {
            Event::Ping => println!("  {at:>5.1?} ping, answered"),
            Event::Message(m) if own(&m.room_id) => println!(
                "  {at:>5.1?} message: {:?}, edited: {}, system: {:?}",
                m.text,
                m.edited_at.is_some(),
                m.system
            ),
            Event::Message(_) => println!("  {at:>5.1?} message in another room"),
            Event::MessageDeleted { room_id, .. } => {
                println!(
                    "  {at:>5.1?} message deleted, in own room: {}",
                    own(&room_id)
                )
            }
            Event::SubscriptionChanged(s) => println!(
                "  {at:>5.1?} subscription changed, own room: {}, unread {}, last seen {}",
                own(&s.room_id),
                s.unread,
                s.last_seen.map(|t| t.to_string()).unwrap_or("never".into())
            ),
            Event::SubscriptionRemoved { .. } => println!("  {at:>5.1?} subscription removed"),
            Event::RoomChanged(r) => println!(
                "  {at:>5.1?} room changed, own room: {}, last message {}",
                own(&r.id),
                r.last_message_at
                    .map(|t| t.to_string())
                    .unwrap_or("none".into())
            ),
            Event::RoomRemoved { .. } => println!("  {at:>5.1?} room removed"),
            // The status, not whose it is.
            Event::UserStatus(p) => println!("  {at:>5.1?} someone's status: {:?}", p.status),
            // What it's about, not what it says.
            Event::Notification(n) => println!(
                "  {at:>5.1?} notification: room kind {:?}, title {}, text {}, message ID {}, sender {}, in a thread {}",
                n.room_kind,
                !n.title.is_empty(),
                !n.text.is_empty(),
                n.message_id.is_some(),
                n.sender_username.is_some(),
                n.thread_id.is_some()
            ),
            Event::Raw(text) => {
                // Only where it came from: its content may be private.
                let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                println!(
                    "  {at:>5.1?} not understood: msg {}, collection {}, event {}",
                    v["msg"], v["collection"], v["fields"]["eventName"]
                );
            }
            Event::ConnectionLost { error } => println!(
                "  {at:>5.1?} connection lost: {}",
                error.map(|e| describe(&e)).unwrap_or("closed".into())
            ),
            Event::Reconnected => println!("  {at:>5.1?} reconnected"),
            Event::Stopped { error } => println!("  {at:>5.1?} stopped: {}", describe(&error)),
            other => println!("  {at:>5.1?} {other:?}"),
        }
    }
}

/// Sends, edits and deletes one message in the user's note-to-self DM.
async fn check_writes(session: &Session, username: &str) {
    println!();
    let room = match session.direct_room(username).await {
        Ok(room) => room,
        Err(error) => {
            println!("note-to-self room → {}", describe(&error));
            return;
        }
    };
    println!("note-to-self room → {:?} room", room.kind);

    let sent = match session.send(&room.id, "rockchat probe test").await {
        Ok(message) => message,
        Err(error) => {
            println!("send → {}", describe(&error));
            return;
        }
    };
    println!(
        "send → {:?}, at {}, by @{}",
        sent.text, sent.sent_at, sent.author.username
    );

    // From here on a message exists: whatever happens, try to delete it.
    match session
        .edit(&room.id, &sent.id, "rockchat probe test (edited)")
        .await
    {
        Ok(edited) => println!(
            "edit → {:?}, edited at {}",
            edited.text,
            edited
                .edited_at
                .map(|t| t.to_string())
                .unwrap_or("(not set)".into())
        ),
        Err(error) => println!("edit → {}", describe(&error)),
    }
    print_latest(session, &room, &sent.id, "history after edit").await;
    check_reactions(session, &room, &sent.id, username).await;
    check_send_with_id(session, &room).await;

    // A reply: a label-less link to the message before the text, which
    // the server should turn into a quote of it.
    let link = format!(
        "{}/direct/{}?msg={}",
        session.client().server().trim_end_matches('/'),
        room.id,
        sent.id
    );
    match session
        .send(&room.id, &format!("[ ]({link}) rockchat probe reply test"))
        .await
    {
        Ok(reply) => {
            let quote = reply.attachments().into_iter().find_map(|a| match a {
                Attachment::Quote(quote) => Some(quote),
                _ => None,
            });
            println!(
                "reply → shown {:?}; quote: {}",
                reply.shown_text(),
                match &quote {
                    Some(quote) => format!(
                        "yes, by {:?}, text {:?}, links back: {}",
                        quote.author,
                        quote.text,
                        quote
                            .message_link
                            .as_deref()
                            .is_some_and(|l| l.contains(&sent.id))
                    ),
                    None => "none".to_owned(),
                }
            );
            match session.delete(&room.id, &reply.id).await {
                Ok(()) => {}
                Err(error) => println!("  delete the reply → {}", describe(&error)),
            }
        }
        Err(error) => println!("reply → {}", describe(&error)),
    }

    match session.delete(&room.id, &sent.id).await {
        Ok(()) => println!("delete → ok"),
        Err(error) => println!("delete → {}", describe(&error)),
    }
    print_latest(session, &room, &sent.id, "history after delete").await;

    check_upload(session, &room).await;
    check_set_status(session).await;
    check_update_profile(session).await;
    check_avatar_refused(session).await;

    let before = last_seen(session, &room.id).await;
    match session.mark_read(&room.id).await {
        Ok(()) => println!(
            "mark read → ok; last seen {before} → {}",
            last_seen(session, &room.id).await
        ),
        Err(error) => println!("mark read → {}", describe(&error)),
    }
}

/// Sends with an ID of our own making: the server should keep it. Then
/// sends again with the same ID, to see how a retry of a message that did
/// arrive is answered. Deletes what it sent.
async fn check_send_with_id(session: &Session, room: &Room) {
    let id = message::new_id();
    match session
        .send_with_id(&room.id, &id, "rockchat probe own-id test")
        .await
    {
        Ok(sent) if sent.id == id => println!("send with own ID → kept ({id})"),
        Ok(sent) => println!("send with own ID → NOT kept: asked {id}, got {}", sent.id),
        Err(error) => {
            println!("send with own ID → {}", describe(&error));
            return;
        }
    }
    match session
        .send_with_id(&room.id, &id, "rockchat probe own-id test (again)")
        .await
    {
        Ok(again) => println!(
            "send again, same ID → accepted: id {}, text {:?}",
            again.id, again.text
        ),
        Err(error) => println!("send again, same ID → {}", describe(&error)),
    }
    if let Err(error) = session.delete(&room.id, &id).await {
        println!("delete own-ID message → {}", describe(&error));
    }
}

/// Reacts to the probe's message and takes it back, printing what the
/// history says each time: names with and without colons, setting what's
/// already set, and whether a plain emoji character is taken.
async fn check_reactions(session: &Session, room: &Room, message_id: &str, username: &str) {
    let show = |label: &'static str| async move {
        match session.history(&room.id, room.kind, 5, None).await {
            Ok(messages) => match messages.iter().find(|m| m.id == message_id) {
                Some(m) => {
                    let list: Vec<String> = m
                        .reactions
                        .iter()
                        .map(|r| {
                            let mine = if r.by(username) { " (mine)" } else { "" };
                            format!("{} ×{}{mine}", r.emoji, r.usernames.len())
                        })
                        .collect();
                    println!("  {label} → reactions: [{}]", list.join(", "));
                }
                None => println!("  {label} → not among the latest 5"),
            },
            Err(error) => println!("  {label} → {}", describe(&error)),
        }
    };
    let react = |emoji: &'static str, on: bool| async move {
        let result = session.react(message_id, emoji, on).await;
        let verb = if on { "react" } else { "unreact" };
        match result {
            Ok(()) => println!("{verb} {emoji:?} → ok"),
            Err(error) => println!("{verb} {emoji:?} → {}", describe(&error)),
        }
    };
    react("thumbsup", true).await;
    react(":tada:", true).await;
    show("after two").await;
    react("thumbsup", true).await;
    show("thumbsup again (should change nothing)").await;
    react("👍", true).await;
    react("not_an_emoji_at_all", true).await;
    react("thumbsup", false).await;
    react(":tada:", false).await;
    show("after taking both back").await;
}

/// Prints what the room's history says about the probe's message.
/// The smallest PNG: one transparent pixel.
const ONE_PIXEL_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

/// Sends a one-pixel picture with a line of text, reads it back, and
/// deletes the message.
async fn check_upload(session: &Session, room: &Room) {
    let with = FileMessage {
        msg: Some("rockchat probe file test".into()),
        description: Some("a description".into()),
        thread_id: None,
    };
    let uploaded = match session
        .upload(&room.id, "probe.png", "image/png", ONE_PIXEL_PNG.to_vec())
        .await
    {
        Ok(uploaded) => {
            println!(
                "upload → file {}, URL a path on the server: {}",
                uploaded.id,
                uploaded.url.starts_with('/')
            );
            uploaded
        }
        Err(error) => {
            println!("upload → {}", describe(&error));
            return;
        }
    };
    let sent = match session.send_upload(&room.id, &uploaded.id, &with).await {
        Ok(message) => message,
        Err(error) => {
            println!("send the upload → {}", describe(&error));
            return;
        }
    };
    let attachments = sent.attachments();
    let image = attachments.iter().find_map(|a| match a {
        Attachment::Image(image) => Some(image),
        _ => None,
    });
    println!(
        "send the upload → text {:?}, shown {:?}; {} attachments, image: {}, \
         description {:?}, dimensions {:?}×{:?}",
        sent.text,
        sent.shown_text(),
        sent.attachment_count(),
        image.is_some(),
        image.and_then(|i| i.file.description.as_deref()),
        image.and_then(|i| i.width),
        image.and_then(|i| i.height),
    );
    if let Some(image) = image {
        match session.download(&image.file.url).await {
            Ok(download) => println!(
                "  download it back → {} bytes, same as sent: {}",
                download.bytes.len(),
                download.bytes == ONE_PIXEL_PNG
            ),
            Err(error) => println!("  download it back → {}", describe(&error)),
        }
    }
    match session.delete(&room.id, &sent.id).await {
        Ok(()) => println!("  delete it → ok"),
        Err(error) => println!("  delete it → {}", describe(&error)),
    }
    check_thumbnail(session, room).await;
}

/// Sends a picture bigger than the server's default thumbnail (480×360):
/// does the message show a smaller copy, and link the whole picture?
async fn check_thumbnail(session: &Session, room: &Room) {
    let (width, height) = (960, 720);
    let png = grey_png(width, height);
    let uploaded = match session
        .upload(&room.id, "probe-big.png", "image/png", png.clone())
        .await
    {
        Ok(uploaded) => uploaded,
        Err(error) => {
            println!("big picture: upload → {}", describe(&error));
            return;
        }
    };
    let with = FileMessage {
        msg: Some("rockchat probe thumbnail test".into()),
        description: None,
        thread_id: None,
    };
    let sent = match session.send_upload(&room.id, &uploaded.id, &with).await {
        Ok(message) => message,
        Err(error) => {
            println!("big picture: send → {}", describe(&error));
            return;
        }
    };
    let attachments = sent.attachments();
    match attachments.iter().find_map(|a| match a {
        Attachment::Image(image) => Some(image),
        _ => None,
    }) {
        None => println!("big picture ({width}×{height}) → no picture in the message"),
        Some(image) => {
            println!(
                "big picture ({width}×{height}, {} bytes) → shown {:?}×{:?}; a separate original: {}",
                png.len(),
                image.width,
                image.height,
                image.original.is_some(),
            );
            for (what, url) in [
                ("shown", image.file.url.as_str()),
                ("whole", image.full_url()),
            ] {
                match session.download(url).await {
                    Ok(download) => println!(
                        "  {what} picture → {} bytes, same as sent: {}",
                        download.bytes.len(),
                        download.bytes == png
                    ),
                    Err(error) => println!("  {what} picture → {}", describe(&error)),
                }
            }
        }
    }
    match session.delete(&room.id, &sent.id).await {
        Ok(()) => println!("  delete it → ok"),
        Err(error) => println!("  delete it → {}", describe(&error)),
    }
}

/// A greyscale gradient as a PNG, uncompressed (stored deflate blocks): no
/// image library needed.
fn grey_png(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        png.extend((data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend(kind);
        png.extend(data);
        let crc = crc32(&png[start..]);
        png.extend(crc.to_be_bytes());
    }
    // Each row: filter 0, then a pixel per byte.
    let mut raw = Vec::with_capacity(((width + 1) * height) as usize);
    for y in 0..height {
        raw.push(0);
        raw.extend((0..width).map(|x| ((x + y) % 256) as u8));
    }
    // zlib: header, stored blocks of up to 65535 bytes, Adler-32.
    let mut zlib = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, block) in blocks.iter().enumerate() {
        zlib.push(u8::from(i + 1 == blocks.len()));
        let len = block.len() as u16;
        zlib.extend(len.to_le_bytes());
        zlib.extend((!len).to_le_bytes());
        zlib.extend(*block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend(((b << 16) | a).to_be_bytes());

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut header = Vec::new();
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 0, 0, 0, 0]); // 8-bit greyscale
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
}

async fn print_latest(session: &Session, room: &Room, message_id: &str, label: &str) {
    match session.history(&room.id, room.kind, 5, None).await {
        Ok(messages) => match messages.iter().find(|m| m.id == message_id) {
            Some(m) => println!(
                "{label} → found: {:?}, system: {:?}, edited: {}",
                m.text,
                m.system,
                m.edited_at.is_some()
            ),
            None => println!("{label} → not among the latest 5"),
        },
        Err(error) => println!("{label} → {}", describe(&error)),
    }
}

/// Rooms' last-message times, joined with when the user last read them.
async fn check_activity(session: &Session, subscriptions: &[Subscription], me: &str) {
    let rooms = match session.rooms().await {
        Ok(rooms) => rooms,
        Err(error) => {
            println!("GET /api/v1/rooms.get → {}", describe(&error));
            return;
        }
    };
    let last_message: HashMap<_, _> = rooms
        .iter()
        .map(|room| (room.id.as_str(), room.last_message_at))
        .collect();

    let (mut seen, mut news, mut unmatched) = (0, 0, 0);
    for subscription in subscriptions {
        seen += usize::from(subscription.last_seen.is_some());
        match last_message.get(subscription.room_id.as_str()) {
            None => unmatched += 1,
            Some(last) => {
                // Something new: a message after the last read (or never read).
                news += usize::from(match (last, subscription.last_seen) {
                    (Some(last), Some(seen)) => *last > seen,
                    (Some(_), None) => true,
                    (None, _) => false,
                });
            }
        }
    }
    println!(
        "GET /api/v1/rooms.get → {} rooms, {} with a last message; of the subscriptions: \
         {} with last seen, {} with messages since, {} with no matching room",
        rooms.len(),
        rooms
            .iter()
            .filter(|room| room.last_message_at.is_some())
            .count(),
        seen,
        news,
        unmatched,
    );

    // Who a DM is with: by user ID (usernames can change). Counts only.
    let direct: Vec<&Room> = rooms
        .iter()
        .filter(|room| room.kind == RoomKind::Direct)
        .collect();
    let with_ids = direct
        .iter()
        .filter(|room| !room.user_ids.is_empty())
        .count();
    let matched = direct
        .iter()
        .filter(|room| room.user_ids.len() == room.usernames.len())
        .count();
    let with_me = direct
        .iter()
        .filter(|room| room.user_ids.iter().any(|id| id == me))
        .count();
    let by_others = |n: usize| {
        direct
            .iter()
            .filter(|room| room.others(me).count() == n)
            .count()
    };
    println!(
        "  direct rooms' members → {} direct, {} with user IDs, {} with as many usernames, \
         {} with you among them; others: {} none (notes to self), {} one, {} more (group DMs)",
        direct.len(),
        with_ids,
        matched,
        with_me,
        by_others(0),
        by_others(1),
        direct.len() - by_others(0) - by_others(1),
    );
}

/// Searching a group: for a word from one of its recent messages, as
/// typed, in capitals, cut short, and as regular expressions, to see how
/// the server matches. Counts only; the word isn't shown.
async fn check_search(session: &Session, room_id: &str, kind: RoomKind) {
    let label = "GET /api/v1/chat.search";
    let messages = match session.history(room_id, kind, 50, None).await {
        Ok(messages) => messages,
        Err(error) => {
            println!(
                "{label} → no history to pick a word from: {}",
                describe(&error)
            );
            return;
        }
    };
    // A plain word of 6+ letters, from the newest message that has one.
    let Some((source, word)) = messages.iter().find_map(|m| {
        m.text
            .split(|c: char| !c.is_alphabetic())
            .find(|w| w.chars().count() >= 6 && w.chars().all(|c| c.is_ascii_lowercase()))
            .map(|w| (m, w.to_owned()))
    }) else {
        println!("{label} → no plain word to search for in the latest messages");
        return;
    };
    let start: String = word.chars().take(4).collect();
    let middle: String = word.chars().skip(1).take(4).collect();
    let tries = [
        ("the word", word.clone()),
        ("in capitals", word.to_uppercase()),
        ("its first 4 letters", start.clone()),
        ("4 letters from its middle", middle.clone()),
        ("/word/i", format!("/{word}/i")),
        ("/WORD/i", format!("/{}/i", word.to_uppercase())),
        ("/WORD/ (no i)", format!("/{}/", word.to_uppercase())),
        ("/middle/i", format!("/{middle}/i")),
        ("/^start/i", format!("/^{start}/i")),
        ("/start.*/i (a regex-only pattern)", format!("/{start}.*/i")),
        ("the word, from:me", format!("{word} from:me")),
        // A slash inside the pattern: cut there, if the server splits on
        // slashes, leaving a dangling backslash; written as \x2F, not.
        (r"/word\/?/i (a slash, escaped)", format!(r"/{word}\/?/i")),
        (
            r"/word\x2F?/i (a slash, as \x2F)",
            format!(r"/{word}\x2F?/i"),
        ),
    ];
    for (what, text) in &tries {
        match session.search(room_id, text, 20, 0).await {
            Ok(found) => {
                let newest_first = found.windows(2).all(|w| w[0].sent_at >= w[1].sent_at);
                println!(
                    "{label} {what} → {} found{}; source message {}",
                    found.len(),
                    if found.len() > 1 {
                        if newest_first {
                            ", newest first"
                        } else {
                            ", NOT newest first"
                        }
                    } else {
                        ""
                    },
                    if found.iter().any(|m| m.id == source.id) {
                        "among them"
                    } else {
                        "missing"
                    },
                );
            }
            Err(error) => println!("{label} {what} → {}", describe(&error)),
        }
    }
    // Paging: the second page of 2 follows the first.
    match (
        session.search(room_id, &format!("/{start}/i"), 2, 0).await,
        session.search(room_id, &format!("/{start}/i"), 2, 2).await,
    ) {
        (Ok(first), Ok(second)) => println!(
            "{label} paging (2 at a time) → pages of {} and {}, {}",
            first.len(),
            second.len(),
            if first.iter().any(|m| second.iter().any(|n| n.id == m.id)) {
                "OVERLAPPING"
            } else {
                "no overlap"
            }
        ),
        (Err(error), _) | (_, Err(error)) => {
            println!("{label} paging → {}", describe(&error))
        }
    }
}

async fn check_history(session: &Session, room_id: &str, kind: RoomKind) {
    let label = format!("history of a {kind:?} room");
    let messages = match session.history(room_id, kind, 50, None).await {
        Ok(messages) => messages,
        Err(error) => {
            println!("{label} → {}", describe(&error));
            return;
        }
    };
    let (Some(newest), Some(oldest)) = (messages.first(), messages.last()) else {
        println!("{label} → no messages");
        return;
    };
    let mut system: Vec<_> = messages
        .iter()
        .filter_map(|m| m.system.as_deref())
        .collect();
    system.sort();
    system.dedup();
    println!(
        "{label} → {} messages, newest {}, oldest {}; {} system (kinds: {}), \
         {} with attachments, {} in threads, {} empty text",
        messages.len(),
        newest.sent_at,
        oldest.sent_at,
        messages.iter().filter(|m| m.system.is_some()).count(),
        system.join(", "),
        messages.iter().filter(|m| m.attachment_count() > 0).count(),
        messages.iter().filter(|m| m.thread_id.is_some()).count(),
        messages.iter().filter(|m| m.text.is_empty()).count(),
    );

    // The page before it: all older than `oldest`, with no message repeated.
    let older = match session
        .history(room_id, kind, 50, Some(oldest.sent_at))
        .await
    {
        Ok(older) => {
            let all_older = older.iter().all(|m| m.sent_at < oldest.sent_at);
            let repeated = older
                .iter()
                .filter(|m| messages.iter().any(|seen| seen.id == m.id))
                .count();
            println!(
                "  older page → {} messages{}; all older: {all_older}, repeated: {repeated}",
                older.len(),
                older
                    .first()
                    .map(|m| format!(", newest {}", m.sent_at))
                    .unwrap_or_default(),
            );
            older
        }
        Err(error) => {
            println!("  older page → {}", describe(&error));
            Vec::new()
        }
    };

    let both = [messages.as_slice(), older.as_slice()].concat();
    check_formatting(&both);
    check_threads(session, room_id, &both).await;
    check_attachments(session, &messages).await;
    check_sync(session, room_id, &messages).await;
}

/// Threads in two pages of history: parents and their counts, replies
/// and whether they were also sent to the room; then one thread's replies,
/// to see which of them the history left out, and whether syncing brings
/// them. Counts only.
async fn check_threads(session: &Session, room_id: &str, messages: &[Message]) {
    let parents: Vec<&Message> = messages
        .iter()
        .filter(|m| m.reply_count.is_some_and(|n| n > 0))
        .collect();
    let replies: Vec<&Message> = messages.iter().filter(|m| m.thread_id.is_some()).collect();
    println!(
        "  threads → {} parents ({} with the last reply's time, {} replies counted); \
         {} replies in the history, {} of them also sent to the room",
        parents.len(),
        parents.iter().filter(|m| m.last_reply_at.is_some()).count(),
        parents.iter().filter_map(|m| m.reply_count).sum::<u32>(),
        replies.len(),
        replies.iter().filter(|m| m.also_in_room).count(),
    );
    let Some(parent) = parents.first() else {
        return;
    };
    let page = match session.thread_replies(&parent.id, 100, 0).await {
        Ok(page) => page,
        Err(error) => {
            println!("  one thread's replies → {}", describe(&error));
            return;
        }
    };
    let in_history = |reply: &Message| messages.iter().any(|m| m.id == reply.id);
    println!(
        "  one thread's replies → {} of {} (parent said {}); all of this thread: {}, \
         oldest first: {}, parent among them: {}; also sent to the room: {}, \
         in the history: {} (of those not sent to the room: {})",
        page.replies.len(),
        page.total,
        parent.reply_count.unwrap_or(0),
        page.replies
            .iter()
            .all(|r| r.thread_id.as_deref() == Some(parent.id.as_str())),
        page.replies
            .windows(2)
            .all(|w| w[0].sent_at <= w[1].sent_at),
        page.replies.iter().any(|r| r.id == parent.id),
        page.replies.iter().filter(|r| r.also_in_room).count(),
        page.replies.iter().filter(|r| in_history(r)).count(),
        page.replies
            .iter()
            .filter(|r| !r.also_in_room && in_history(r))
            .count(),
    );
    // Whether keeping a room current through sync also brings the replies
    // the history leaves out.
    let since = parent.sent_at - SignedDuration::from_millis(1);
    match session.sync_messages(room_id, since).await {
        Ok(changes) => println!(
            "  sync since that parent → {} updated, {} of them thread replies not sent to the room",
            changes.updated.len(),
            changes
                .updated
                .iter()
                .filter(|m| m.thread_id.is_some() && !m.also_in_room)
                .count(),
        ),
        Err(error) => println!("  sync since that parent → {}", describe(&error)),
    }
}

/// What formatting the server parsed in these messages, and their link
/// previews. Kinds and counts only: nothing anyone wrote.
fn check_formatting(messages: &[Message]) {
    let mut kinds: HashMap<String, usize> = HashMap::new();
    let mut with_markup = 0;
    for message in messages.iter().filter(|m| m.system.is_none()) {
        if let Some(blocks) = message.markup() {
            with_markup += 1;
            for kind in markup::kinds(&blocks) {
                *kinds.entry(kind).or_default() += 1;
            }
        }
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let ordinary = messages.iter().filter(|m| m.system.is_none()).count();
    println!(
        "  formatting → {with_markup} of {ordinary} with the server's tree; kinds: {}",
        kinds
            .iter()
            .map(|(kind, n)| format!("{kind} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let links: Vec<_> = messages.iter().flat_map(Message::link_previews).collect();
    println!(
        "  links → {} in {} messages; {} with a preview: {} with a title, {} a description, \
         {} a picture ({} on another server)",
        links.len(),
        messages
            .iter()
            .filter(|m| !m.link_previews().is_empty())
            .count(),
        links.iter().filter(|l| l.has_preview()).count(),
        links.iter().filter(|l| l.title.is_some()).count(),
        links.iter().filter(|l| l.description.is_some()).count(),
        links.iter().filter(|l| l.image.is_some()).count(),
        links
            .iter()
            .filter(|l| l.image.as_deref().is_some_and(|i| i.starts_with("http")))
            .count(),
    );
}

/// The server's custom emoji: how many, which picture formats, and whether
/// one picture downloads. No names.
async fn check_custom_emojis(session: &Session) {
    let emojis = match session.custom_emojis().await {
        Ok(emojis) => emojis,
        Err(error) => {
            println!("GET /api/v1/emoji-custom.list → {}", describe(&error));
            return;
        }
    };
    let mut formats: HashMap<&str, usize> = HashMap::new();
    for emoji in &emojis {
        *formats.entry(emoji.extension.as_str()).or_default() += 1;
    }
    let mut formats: Vec<_> = formats.into_iter().collect();
    formats.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    println!(
        "GET /api/v1/emoji-custom.list → {} custom emoji, {} with aliases; formats: {}",
        emojis.len(),
        emojis.iter().filter(|e| !e.aliases.is_empty()).count(),
        formats
            .iter()
            .map(|(format, n)| format!("{format} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if let Some(emoji) = emojis.first() {
        match session.download_path(&emoji.path()).await {
            Ok(file) => println!(
                "  one emoji's picture → {} bytes, {}",
                file.bytes.len(),
                file.content_type.as_deref().unwrap_or("no type")
            ),
            Err(error) => println!("  one emoji's picture → {}", describe(&error)),
        }
    }
}

/// What the page's attachments are, and whether one picture downloads.
/// Kinds, counts and sizes only: nothing anyone wrote or sent.
async fn check_attachments(session: &Session, page: &[Message]) {
    let raw: usize = page.iter().map(Message::attachment_count).sum();
    if raw == 0 {
        return;
    }
    let attachments: Vec<Attachment> = page.iter().flat_map(Message::attachments).collect();
    let images: Vec<_> = attachments
        .iter()
        .filter_map(|a| match a {
            Attachment::Image(image) => Some(image),
            _ => None,
        })
        .collect();
    let count = |kind: fn(&Attachment) -> bool| attachments.iter().filter(|a| kind(a)).count();
    println!(
        "  attachments → {raw}: {} images ({} with dimensions, {} with a preview), \
         {} videos, {} audio, {} files, {} quotes; {} not understood",
        images.len(),
        images
            .iter()
            .filter(|i| i.width.is_some() && i.height.is_some())
            .count(),
        images.iter().filter(|i| i.preview.is_some()).count(),
        count(|a| matches!(a, Attachment::Video(_))),
        count(|a| matches!(a, Attachment::Audio(_))),
        count(|a| matches!(a, Attachment::File(_))),
        count(|a| matches!(a, Attachment::Quote(_))),
        raw - attachments.len(),
    );
    let mut types: Vec<String> = attachments
        .iter()
        .filter_map(|a| match a {
            Attachment::Image(i) => i.file.content_type.clone(),
            Attachment::Video(f) | Attachment::Audio(f) => f.content_type.clone(),
            Attachment::File(f) => f.format.as_ref().map(|format| format!("{format} (format)")),
            Attachment::Quote(_) => None,
        })
        .collect();
    types.sort();
    types.dedup();
    println!("  attachment types → {}", types.join(", "));

    let Some(image) = images.first() else {
        return;
    };
    let on_server = image.file.url.starts_with('/');
    match session.download(&image.file.url).await {
        Ok(download) => {
            let magic = match download.bytes.get(..4) {
                Some([0x89, b'P', b'N', b'G']) => "PNG",
                Some([0xFF, 0xD8, 0xFF, _]) => "JPEG",
                Some([b'G', b'I', b'F', _]) => "GIF",
                Some([b'R', b'I', b'F', b'F']) => "RIFF/WebP",
                _ => "unrecognised",
            };
            println!(
                "  an image (URL a path on the server: {on_server}) → {} bytes, {}, data: {magic}; \
                 said {:?} bytes, {:?}×{:?}",
                download.bytes.len(),
                download.content_type.as_deref().unwrap_or("no type"),
                image.file.size,
                image.width,
                image.height,
            );
        }
        Err(error) => println!(
            "  an image (URL a path on the server: {on_server}) → {}",
            describe(&error)
        ),
    }
}

/// Changes since three points in the page just fetched: since its newest
/// update (nothing should come back), since its oldest message was sent
/// (at least the page should), and since a year before that.
async fn check_sync(session: &Session, room_id: &str, page: &[Message]) {
    let with_update = page.iter().filter(|m| m.updated_at.is_some()).count();
    println!("  _updatedAt on {with_update} of {} messages", page.len());
    let Some(newest_update) = page.iter().filter_map(|m| m.updated_at).max() else {
        return;
    };
    let oldest_sent = page
        .iter()
        .map(|m| m.sent_at)
        .min()
        .unwrap_or(newest_update);
    let year_before = oldest_sent - SignedDuration::from_hours(24 * 365);
    for (label, since) in [
        ("since the newest update", newest_update),
        ("since the oldest message", oldest_sent),
        ("since a year before it", year_before),
    ] {
        match session.sync_messages(room_id, since).await {
            Ok(changes) => {
                let from_page = changes
                    .updated
                    .iter()
                    .filter(|m| page.iter().any(|p| p.id == m.id))
                    .count();
                let all_newer = changes
                    .updated
                    .iter()
                    .all(|m| m.updated_at.is_some_and(|at| at > since));
                println!(
                    "  sync {label} → {} updated ({from_page} from the page, all updated \
                     after: {all_newer}), {} deleted, more: {}",
                    changes.updated.len(),
                    changes.deleted.len(),
                    changes.more
                );
            }
            Err(error) => println!("  sync {label} → {}", describe(&error)),
        }
    }
}

/// Logs in with a password, asking for 2FA codes until one works.
/// Returns `None` (after printing why) if the login fails for another reason.
async fn password_login(
    client: &Client,
    user: &str,
    password: &str,
) -> io::Result<Option<LoginData>> {
    let mut code = None;
    loop {
        let request = LoginRequest::Password {
            user: user.to_owned(),
            password: password.to_owned(),
            code: code.take(),
        };
        match client.login(&request).await {
            Ok(login) => return Ok(Some(login)),
            // The server wants a 2FA code (first time, or again after a wrong one).
            Err(Error::Api(error)) => match error.kind() {
                ApiErrorKind::TwoFactorRequired(challenge)
                | ApiErrorKind::TwoFactorInvalid(challenge) => {
                    println!("\n{error}");
                    code = Some(prompt(&format!("2FA code ({:?})", challenge.method))?);
                }
                _ => {
                    println!("\nLogin failed: {}", describe(&Error::Api(error)));
                    return Ok(None);
                }
            },
            Err(error) => {
                println!("\nLogin failed: {}", describe(&error));
                return Ok(None);
            }
        }
    }
}

/// One line for an error, with the `ApiErrorKind` when the server sent one.
fn describe(error: &Error) -> String {
    match error {
        Error::Api(api) => format!("{api} → {:?}", api.kind()),
        other => other.to_string(),
    }
}

fn prompt(label: &str) -> io::Result<String> {
    print!("{label}: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn yes_no(yes: bool) -> &'static str {
    if yes { "yes" } else { "no" }
}
