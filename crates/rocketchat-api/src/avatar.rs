//! Profile pictures of users and rooms.
//!
//! Avatars live outside the REST API, at `/avatar/...`. They're plain images
//! (PNG here), not JSON. Servers can require a login to see them
//! (`Accounts_AvatarBlockUnauthenticatedAccess`); then use
//! [`Session::avatar`](crate::Session::avatar), which sends the credentials,
//! instead of a bare [`Client::avatar_url`](crate::Client::avatar_url).

/// Whose avatar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarOf<'a> {
    /// A user, by username. For a direct message, use the other person's.
    User(&'a str),
    /// A channel or group, by room ID.
    Room(&'a str),
}

impl AvatarOf<'_> {
    /// The path on the server, asking for a `size`×`size` PNG.
    pub(crate) fn path(self, size: u32) -> String {
        let subject = match self {
            AvatarOf::User(username) => encode(username),
            AvatarOf::Room(room_id) => format!("room/{}", encode(room_id)),
        };
        format!("/avatar/{subject}?format=png&size={size}")
    }
}

/// A downloaded avatar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Avatar {
    /// The image's media type as the server sent it, e.g. `image/png`. A user's
    /// uploaded picture may come back in its own format, whatever was asked.
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// Makes a name safe to put in a URL path: anything but letters, digits and
/// `-._~` becomes `%XX`. Usernames may contain e.g. `@` or spaces.
pub(crate) fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            AvatarOf::User("alice").path(64),
            "/avatar/alice?format=png&size=64"
        );
        assert_eq!(
            AvatarOf::Room("GENERAL").path(32),
            "/avatar/room/GENERAL?format=png&size=32"
        );
    }

    #[test]
    fn odd_usernames_are_encoded() {
        assert_eq!(
            AvatarOf::User("ann lee/ö").path(1),
            "/avatar/ann%20lee%2F%C3%B6?format=png&size=1"
        );
    }
}
