//! Information about the server itself.

use serde::Deserialize;
use serde_json::Value;

/// The answer of `GET /api/info`, which needs no login. Not in the official docs;
/// Ruqola uses it to read the server version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerInfo {
    /// e.g. "7.10.0".
    pub version: String,
}

/// One of the settings anyone may read, from [`crate::Client::public_settings`].
/// Their values are of many shapes: text, numbers, flags, or objects (an
/// uploaded logo is `{"url": ..., "defaultUrl": ...}`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PublicSetting {
    /// e.g. `Site_Name`.
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Deserialize)]
pub(crate) struct PublicSettingsResponse {
    pub settings: Vec<PublicSetting>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_server_info() {
        let info: ServerInfo =
            serde_json::from_value(json!({ "success": true, "version": "7.10.0" })).unwrap();

        assert_eq!(info.version, "7.10.0");
    }
}
