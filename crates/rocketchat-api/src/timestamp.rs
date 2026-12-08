//! Reading Rocket.Chat timestamps, which come in two shapes:
//! - REST: an ISO 8601 string, `"2026-12-08T18:47:31.033Z"`;
//! - realtime (Meteor's EJSON): `{"$date": 1796755651033}`, milliseconds since 1970.
//!
//! Use with `#[serde(deserialize_with = "timestamp::required")]` (or `optional`).

use jiff::Timestamp;
use serde::{Deserialize, Deserializer};

#[derive(Deserialize)]
#[serde(untagged)]
enum Shape {
    Iso(Timestamp),
    Ejson {
        #[serde(rename = "$date")]
        millis: i64,
    },
}

impl Shape {
    fn into_timestamp<E: serde::de::Error>(self) -> Result<Timestamp, E> {
        match self {
            Shape::Iso(timestamp) => Ok(timestamp),
            Shape::Ejson { millis } => Timestamp::from_millisecond(millis).map_err(E::custom),
        }
    }
}

/// A timestamp that must be there.
pub(crate) fn required<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
    Shape::deserialize(deserializer)?.into_timestamp()
}

/// A timestamp that may be missing or `null`. Pair with `#[serde(default)]`,
/// so a missing field becomes `None` instead of an error.
pub(crate) fn optional<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Timestamp>, D::Error> {
    Option::<Shape>::deserialize(deserializer)?
        .map(Shape::into_timestamp)
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Deserialize)]
    struct Both {
        #[serde(deserialize_with = "required")]
        at: Timestamp,
        #[serde(default, deserialize_with = "optional")]
        maybe: Option<Timestamp>,
    }

    #[test]
    fn both_shapes_agree() {
        let rest: Both =
            serde_json::from_value(json!({ "at": "2016-12-09T12:50:51.555Z" })).unwrap();
        let realtime: Both =
            serde_json::from_value(json!({ "at": { "$date": 1481287851555_i64 } })).unwrap();

        assert_eq!(rest.at, realtime.at);
    }

    #[test]
    fn optional_can_be_missing_null_or_set() {
        let at = json!("2016-12-09T12:50:51.555Z");
        let missing: Both = serde_json::from_value(json!({ "at": at })).unwrap();
        let null: Both = serde_json::from_value(json!({ "at": at, "maybe": null })).unwrap();
        let set: Both = serde_json::from_value(json!({ "at": at, "maybe": at })).unwrap();

        assert_eq!(missing.maybe, None);
        assert_eq!(null.maybe, None);
        assert_eq!(set.maybe, Some(set.at));
    }
}
