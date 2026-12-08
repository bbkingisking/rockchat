//! Users, as Rocket.Chat returns them in many responses.

use serde::Deserialize;

/// A Rocket.Chat user. Only the fields we use; serde ignores the rest of the JSON.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct User {
    /// Server-assigned ID, sent as `_id` (a MongoDB convention).
    #[serde(rename = "_id")]
    pub id: String,
    /// The `@handle`.
    pub username: String,
    /// Display name. Not every user has one.
    pub name: Option<String>,
}
