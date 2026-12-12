//! Who's around: everyone's status, kept from the server's list and its live
//! changes. Online, away and busy are kept; offline (and a status newer than
//! us) is not, so anyone missing is offline.
//!
//! Plain data, no GPUI, so it can be tested on its own.

use std::collections::HashMap;

use rocketchat_api::user::{Presence, UserStatus};

/// The status of everyone who isn't offline, by username.
#[derive(Default)]
pub struct Statuses(HashMap<String, UserStatus>);

/// Whether a status is worth keeping: anything but offline.
fn around(status: UserStatus) -> bool {
    matches!(
        status,
        UserStatus::Online | UserStatus::Away | UserStatus::Busy
    )
}

impl Statuses {
    /// Starts over from the server's list (anyone missing is offline).
    pub fn replace(&mut self, everyone: Vec<Presence>) {
        self.0 = everyone
            .into_iter()
            .filter(|presence| around(presence.status))
            .map(|presence| (presence.username, presence.status))
            .collect();
    }

    /// Takes in one change. Says whether anyone's status changed: going
    /// from offline to "invisible", say, changes nothing here.
    pub fn apply(&mut self, presence: Presence) -> bool {
        if around(presence.status) {
            self.0.insert(presence.username, presence.status) != Some(presence.status)
        } else {
            self.0.remove(&presence.username).is_some()
        }
    }

    /// The status of the people in a DM, besides `me`; `None` if they're all
    /// offline. A DM's name is the other person's username; a DM with
    /// several people lists theirs, separated by commas, and shows the most
    /// around of them: online, then busy, then away. Your note to self is
    /// named after you alone, and shows `my_status`, as your own @ does
    /// (the server's list leaves you out when you're invisible, and your
    /// own changes are kept apart from everyone's).
    pub fn in_direct(
        &self,
        name: &str,
        me: &str,
        my_status: Option<UserStatus>,
    ) -> Option<UserStatus> {
        let others: Vec<&str> = name
            .split(',')
            .map(str::trim)
            .filter(|username| *username != me)
            .collect();
        if others.is_empty() {
            return my_status.filter(|status| around(*status));
        }
        others
            .into_iter()
            .filter_map(|username| self.0.get(username).copied())
            .max_by_key(|status| match status {
                UserStatus::Online => 3,
                UserStatus::Busy => 2,
                _ => 1,
            })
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
    fn statuses_from_the_list_and_changes() {
        let mut statuses = Statuses::default();
        statuses.replace(vec![
            presence("alice", UserStatus::Online),
            presence("bob", UserStatus::Away),
            presence("erin", UserStatus::Offline),
        ]);
        assert_eq!(
            statuses.in_direct("alice", "me", None),
            Some(UserStatus::Online)
        );
        assert_eq!(
            statuses.in_direct("bob", "me", None),
            Some(UserStatus::Away)
        );
        assert_eq!(statuses.in_direct("erin", "me", None), None);

        assert!(statuses.apply(presence("bob", UserStatus::Busy)));
        assert_eq!(
            statuses.in_direct("bob", "me", None),
            Some(UserStatus::Busy)
        );
        assert!(statuses.apply(presence("alice", UserStatus::Offline)));
        assert_eq!(statuses.in_direct("alice", "me", None), None);
        assert!(
            !statuses.apply(presence("bob", UserStatus::Busy)),
            "busy again: no news"
        );
        assert!(
            !statuses.apply(presence("alice", UserStatus::Unknown)),
            "offline to something new: still offline, no news"
        );
    }

    #[test]
    fn several_people_and_yourself() {
        let mut statuses = Statuses::default();
        statuses.replace(vec![
            presence("me", UserStatus::Online),
            presence("carol", UserStatus::Away),
            presence("frank", UserStatus::Busy),
        ]);
        assert_eq!(
            statuses.in_direct("dave, carol", "me", None),
            Some(UserStatus::Away),
            "anyone around counts"
        );
        assert_eq!(
            statuses.in_direct("carol, frank", "me", None),
            Some(UserStatus::Busy),
            "the most around of them"
        );
        assert_eq!(statuses.in_direct("dave", "me", None), None);
        assert_eq!(
            statuses.in_direct("me", "me", Some(UserStatus::Busy)),
            Some(UserStatus::Busy),
            "your note to self shows your own status, not the list's"
        );
        assert_eq!(
            statuses.in_direct("me", "me", Some(UserStatus::Offline)),
            None,
            "and offline when you are"
        );
        assert_eq!(
            statuses.in_direct("me", "me", None),
            None,
            "or not known yet"
        );
    }
}
