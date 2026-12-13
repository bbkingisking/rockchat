//! Links that open something in a Rocket.Chat app: `rocketchat://` deep
//! links, and the same on Rocket.Chat's redirector, `https://go.rocket.chat/`.
//! Plain parsing; what to do with one is the app's business.
//!
//! As the official desktop app reads them: the action is the deep link's
//! host (`rocketchat://room?...`) or the redirector's path
//! (`https://go.rocket.chat/room?...`), and the rest is in the query:
//! `host` (the server, without a scheme) and usually `path`, e.g.
//!
//! - `rocketchat://room?host=chat.example.com&path=channel/general`
//! - `https://go.rocket.chat/invite?host=chat.example.com&path=invite%2FdW97Yo`
//! - `rocketchat://auth?host=chat.example.com&token=...&userId=...`

use std::fmt;

use url::Url;

/// The scheme deep links use.
pub const SCHEME: &str = "rocketchat";
/// Rocket.Chat's redirector, which links point at to open in an app.
const REDIRECTOR: &str = "go.rocket.chat";

/// What a link asks for.
#[derive(Clone, PartialEq, Eq)]
pub enum Link {
    /// Open a room on `server`.
    Room { server: LinkServer, room: RoomPath },
    /// Join a room through an invite, its token being the end of
    /// `/invite/<token>`.
    Invite { server: LinkServer, token: String },
    /// A login made in the browser, handed back: a token to resume.
    Login {
        server: LinkServer,
        user_id: String,
        token: String,
    },
    /// A SAML login made in the browser, handed back: a credential to
    /// exchange for a login.
    SamlLogin {
        server: LinkServer,
        credential_token: String,
    },
    /// An action this library doesn't know (e.g. `conference`), or one
    /// missing what it needs.
    Other { action: String },
}

// By hand, so a link's login token never ends up in a log.
impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Link::Room { server, room } => write!(f, "Room({server:?}, {room:?})"),
            Link::Invite { server, .. } => write!(f, "Invite({server:?}, <token>)"),
            Link::Login {
                server, user_id, ..
            } => {
                write!(f, "Login({server:?}, {user_id}, <token>)")
            }
            Link::SamlLogin { server, .. } => write!(f, "SamlLogin({server:?}, <token>)"),
            Link::Other { action } => write!(f, "Other({action})"),
        }
    }
}

/// The server a link is for, as links name it: a host, maybe with a port
/// and a path (`chat.example.com`, `localhost:3000`, `example.com/chat`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkServer {
    pub host: String,
    /// `false` when the link says the server is plain `http` (the
    /// redirector's `secure=no`); links don't say otherwise, so `https`.
    pub secure: bool,
}

impl LinkServer {
    /// The server's base URL, e.g. `https://chat.example.com`.
    pub fn url(&self) -> String {
        let scheme = if self.secure { "https" } else { "http" };
        format!("{scheme}://{}", self.host)
    }

    /// Whether this is the server at `url` (e.g. `https://chat.example.com/`),
    /// by host (and port and path), not scheme: links rarely say the scheme.
    pub fn is(&self, url: &str) -> bool {
        let host = url
            .split_once("://")
            .map_or(url, |(_, rest)| rest)
            .trim_end_matches('/');
        host.eq_ignore_ascii_case(&self.host)
    }
}

/// Which room, as a room's address in the web client names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomPath {
    /// A public channel, by name.
    Channel(String),
    /// A private group, by name.
    Group(String),
    /// A direct message, by the other user's username (or, for a group DM,
    /// the room's ID).
    Direct(String),
}

impl Link {
    /// Reads a link: a `rocketchat://` deep link or a `go.rocket.chat` one.
    /// `None` for anything else, e.g. a plain web address.
    pub fn parse(text: &str) -> Option<Link> {
        let url = Url::parse(text.trim()).ok()?;
        let action = if url.scheme() == SCHEME {
            url.host_str()?.to_owned()
        } else if url.scheme() == "https" && url.host_str() == Some(REDIRECTOR) {
            url.path().trim_matches('/').to_owned()
        } else {
            return None;
        };
        let query = |key: &str| {
            url.query_pairs()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.into_owned())
                .filter(|value| !value.is_empty())
        };
        let other = || {
            Some(Link::Other {
                action: action.clone(),
            })
        };
        let Some(host) = query("host") else {
            return other();
        };
        let server = LinkServer {
            host: host
                .split_once("://")
                .map_or(host.as_str(), |(_, rest)| rest)
                .trim_end_matches('/')
                .to_owned(),
            secure: query("secure").as_deref() != Some("no") && !host.starts_with("http://"),
        };
        let path = query("path").unwrap_or_default();
        let path = path.trim_start_matches('/');
        let link = match action.as_str() {
            "room" => {
                let (kind, name) = path.split_once('/')?;
                // Nothing after the name: `channel/general/thread/...` opens
                // the channel.
                let name = name.split('/').next().filter(|name| !name.is_empty())?;
                let room = match kind {
                    "channel" => RoomPath::Channel(name.to_owned()),
                    "group" => RoomPath::Group(name.to_owned()),
                    "direct" => RoomPath::Direct(name.to_owned()),
                    _ => return other(),
                };
                Link::Room { server, room }
            }
            "invite" => match path.strip_prefix("invite/") {
                Some(token) if !token.is_empty() && !token.contains('/') => Link::Invite {
                    server,
                    token: token.to_owned(),
                },
                _ => return other(),
            },
            "auth" if query("type").as_deref() == Some("saml") => match query("credentialToken") {
                Some(credential_token) => Link::SamlLogin {
                    server,
                    credential_token,
                },
                None => return other(),
            },
            "auth" => match (query("userId"), query("token")) {
                (Some(user_id), Some(token)) => Link::Login {
                    server,
                    user_id,
                    token,
                },
                _ => return other(),
            },
            _ => return other(),
        };
        Some(link)
    }

    /// The server the link is for, if any.
    pub fn server(&self) -> Option<&LinkServer> {
        match self {
            Link::Room { server, .. }
            | Link::Invite { server, .. }
            | Link::Login { server, .. }
            | Link::SamlLogin { server, .. } => Some(server),
            Link::Other { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(host: &str) -> LinkServer {
        LinkServer {
            host: host.into(),
            secure: true,
        }
    }

    #[test]
    fn room_links() {
        assert_eq!(
            Link::parse("rocketchat://room?host=chat.example.com&path=channel/general"),
            Some(Link::Room {
                server: server("chat.example.com"),
                room: RoomPath::Channel("general".into()),
            })
        );
        // The redirector's form, its path escaped, as the web client makes them.
        assert_eq!(
            Link::parse("https://go.rocket.chat/room?host=chat.example.com&path=%2Fgroup%2Fsecret"),
            Some(Link::Room {
                server: server("chat.example.com"),
                room: RoomPath::Group("secret".into()),
            })
        );
        assert_eq!(
            Link::parse("rocketchat://room?host=chat.example.com&path=direct/alice/thread/abc"),
            Some(Link::Room {
                server: server("chat.example.com"),
                room: RoomPath::Direct("alice".into()),
            })
        );
    }

    #[test]
    fn invite_links() {
        // From the local server (8.0): the redirector, plain http.
        let link = Link::parse(
            "https://go.rocket.chat/invite?host=localhost%3A3000&path=invite%2Fdw97Yo&secure=no",
        )
        .unwrap();

        assert_eq!(
            link,
            Link::Invite {
                server: LinkServer {
                    host: "localhost:3000".into(),
                    secure: false
                },
                token: "dw97Yo".into(),
            }
        );
        assert_eq!(link.server().unwrap().url(), "http://localhost:3000");
        assert!(link.server().unwrap().is("http://localhost:3000/"));
        assert!(!link.server().unwrap().is("https://localhost:3001"));
    }

    #[test]
    fn login_links() {
        assert_eq!(
            Link::parse("rocketchat://auth?host=chat.example.com&token=tok&userId=u1"),
            Some(Link::Login {
                server: server("chat.example.com"),
                user_id: "u1".into(),
                token: "tok".into(),
            })
        );
        assert_eq!(
            Link::parse("rocketchat://auth?host=chat.example.com&type=saml&credentialToken=c"),
            Some(Link::SamlLogin {
                server: server("chat.example.com"),
                credential_token: "c".into(),
            })
        );
    }

    #[test]
    fn debug_hides_tokens() {
        let link = Link::parse("rocketchat://auth?host=h&token=secret-token&userId=u1").unwrap();

        assert!(!format!("{link:?}").contains("secret-token"));
    }

    #[test]
    fn other_links() {
        assert_eq!(
            Link::parse("rocketchat://conference?host=h&path=conference/x"),
            Some(Link::Other {
                action: "conference".into()
            })
        );
        // Missing what they need.
        assert_eq!(
            Link::parse("rocketchat://room?path=channel/general"),
            Some(Link::Other {
                action: "room".into()
            })
        );
        assert_eq!(
            Link::parse("rocketchat://room?host=h&path=livechat/x"),
            Some(Link::Other {
                action: "room".into()
            })
        );
        // Not ours at all.
        assert_eq!(
            Link::parse("https://chat.example.com/channel/general"),
            None
        );
        assert_eq!(Link::parse("--log"), None);
    }
}
