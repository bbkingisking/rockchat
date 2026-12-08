//! [`Client`]: talks to one Rocket.Chat server over HTTP.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::auth::{LoginData, LoginRequest, LoginResponse};
use crate::error::{ApiError, Error};

/// A connection to one Rocket.Chat server.
///
/// Cheap to clone: clones share the same connection pool.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    /// e.g. `https://chat.example.com`, without a trailing slash.
    server: String,
}

impl Client {
    /// `server` is the base URL, e.g. `https://chat.example.com`.
    pub fn new(server: impl Into<String>) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            // A stable User-Agent matters: the server trusts a device for a while after
            // a 2FA check, recognizing it partly by this header.
            .user_agent(concat!("rocketchat-api/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let server = server.into().trim_end_matches('/').to_owned();
        Ok(Self { http, server })
    }

    /// Logs in. With 2FA, the first attempt fails with an [`ApiError`] whose
    /// kind is `TwoFactorRequired`; retry with the code in the request.
    pub async fn login(&self, request: &LoginRequest) -> Result<LoginData, Error> {
        let response: LoginResponse = self.post("/api/v1/login", request).await?;
        Ok(response.data)
    }

    /// POSTs `body` as JSON and parses the answer: as `T` on success, as an [`ApiError`] otherwise.
    async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, Error> {
        let url = format!("{}{path}", self.server);
        let response = self.http.post(url).json(body).send().await?;

        let status = response.status();
        let bytes = response.bytes().await?;
        let unexpected = |source| Error::UnexpectedResponse {
            status: status.as_u16(),
            source,
        };

        if status.is_success() {
            serde_json::from_slice(&bytes).map_err(unexpected)
        } else {
            let api_error: ApiError = serde_json::from_slice(&bytes).map_err(unexpected)?;
            Err(api_error.into())
        }
    }
}
