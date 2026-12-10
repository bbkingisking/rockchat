//! Who's online: kept from the server's list and its live changes. Only
//! "online" counts here; away, busy and offline are all "not online".
//!
//! Plain data, no GPUI, so it can be tested on its own.

use std::collections::HashSet;

use rocketchat_api::user::{Presence, UserStatus};

/// The usernames of everyone online.
#[derive(Default)]
pub struct Online(HashSet<String>);

impl Online {
    /// Starts over from the server's list (anyone missing is offline).
    pub fn replace(&mut self, everyone: Vec<Presence>) {
        self.0 = everyone
            .into_iter()
            .filter(|presence| presence.status == UserStatus::Online)
            .map(|presence| presence.username)
            .collect();
    }

    /// Takes in one change. Says whether anyone came or went: going from
    /// away to busy, say, changes nothing here.
    pub fn apply(&mut self, presence: Presence) -> bool {
        if presence.status == UserStatus::Online {
            self.0.insert(presence.username)
        } else {
            self.0.remove(&presence.username)
        }
    }

    /// Whether anyone in a DM, besides `me`, is online. A DM's name is the
    /// other person's username; a DM with several people lists theirs,
    /// separated by commas.
    pub fn in_direct(&self, name: &str, me: &str) -> bool {
        name.split(',')
            .map(str::trim)
            .any(|username| username != me && self.0.contains(username))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presence(username: &str, status: UserStatus) -> Presence {
        Presence {
            user_id: format!("id-{username}"),
            username: username.to_owned(),
            status,
        }
    }

    #[test]
    fn online_from_the_list_and_changes() {
        let mut online = Online::default();
        online.replace(vec![
            presence("alice", UserStatus::Online),
            presence("bob", UserStatus::Away),
        ]);
        assert!(online.in_direct("alice", "me"));
        assert!(!online.in_direct("bob", "me"), "away isn't online");

        assert!(online.apply(presence("bob", UserStatus::Online)));
        assert!(online.in_direct("bob", "me"));
        assert!(online.apply(presence("alice", UserStatus::Busy)));
        assert!(!online.in_direct("alice", "me"));
        assert!(
            !online.apply(presence("alice", UserStatus::Away)),
            "busy to away: no news"
        );
    }

    #[test]
    fn several_people_and_yourself() {
        let mut online = Online::default();
        online.replace(vec![
            presence("me", UserStatus::Online),
            presence("carol", UserStatus::Online),
        ]);
        assert!(
            online.in_direct("dave, carol", "me"),
            "anyone online counts"
        );
        assert!(!online.in_direct("dave", "me"));
        assert!(!online.in_direct("me", "me"), "your own note-to-self DM");
    }
}
