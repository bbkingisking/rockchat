//! Information about the server itself.

use serde::Deserialize;

/// The answer of `GET /api/info`, which needs no login. Not in the official docs;
/// Ruqola uses it to read the server version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerInfo {
    /// e.g. "7.10.0".
    pub version: String,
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
