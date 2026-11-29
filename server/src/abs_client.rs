use anyhow::Result;
use reqwest::{Client, header};

use crate::models::{
    AbsApiKey, AbsApiKeyCreated, AbsItemResponse, AbsLoginResponse, AbsMeResponse, AbsUserSummary, ItemInfo,
};
use uuid::Uuid;

/// True when ABS answered 401 or 403, i.e. it refused the token itself (expired,
/// deleted or never valid), as opposed to ABS being unreachable or erroring.
pub fn is_auth_refusal(err: &anyhow::Error) -> bool {
    err.downcast_ref::<reqwest::Error>()
        .and_then(|e| e.status())
        .is_some_and(|s| s == reqwest::StatusCode::UNAUTHORIZED || s == reqwest::StatusCode::FORBIDDEN)
}

/// True when ABS answered with a 4xx: the request itself is wrong (no such
/// item, no access to its library), so asking again won't help.
pub fn is_client_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<reqwest::Error>()
        .and_then(|e| e.status())
        .is_some_and(|s| s.is_client_error())
}

/// How long a token check, or an item lookup, may take (see `AbsClient::me`).
pub const ME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub struct AbsClient {
    client: Client,
    base_url: String,
}

impl AbsClient {
    pub fn new(base_url: String) -> Self {
        let mut default_headers = header::HeaderMap::new();
        default_headers.insert(header::USER_AGENT, header::HeaderValue::from_static("abs-party/1.0"));
        default_headers.insert(header::ACCEPT, header::HeaderValue::from_static("application/json"));
        Self {
            client: Client::builder()
                .default_headers(default_headers)
                .build()
                .expect("failed to build reqwest client"),
            base_url,
        }
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<AbsLoginResponse> {
        let resp = self
            .client
            .post(format!("{}/login", self.base_url))
            .json(&serde_json::json!({ "username": username, "password": password }))
            .send()
            .await?
            .error_for_status()?
            .json::<AbsLoginResponse>()
            .await?;
        Ok(resp)
    }

    /// Who the token belongs to. Every join and rejoin waits on this, and the
    /// connection answers no pings meanwhile, so it gives up after
    /// `ME_TIMEOUT` rather than hang: the page then hears `unavailable` and
    /// asks again, well before its own 15 s dead-connection check fires.
    pub async fn me(&self, token: &str) -> Result<AbsMeResponse> {
        let resp = self
            .client
            .get(format!("{}/api/me", self.base_url))
            .timeout(ME_TIMEOUT)
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json::<AbsMeResponse>()
            .await?;
        Ok(resp)
    }

    /// The item (or one episode of a podcast) plus where `token`'s user would
    /// start playing it. Fails if the item doesn't exist or the user can't
    /// access its library; `Ok(None)` when `episode_id` isn't one of its
    /// episodes. Gives up after `ME_TIMEOUT` like `me`, so a hung ABS answers
    /// `unavailable` instead of holding the room's creation.
    pub async fn item(&self, token: &str, item_id: Uuid, episode_id: Option<&str>) -> Result<Option<(ItemInfo, f64)>> {
        let mut query = vec![("expanded", "1"), ("include", "progress")];
        // ABS gives the episode's own progress when asked for it by id
        // (LibraryItemController.findOne reads `episode` with include=progress).
        if let Some(ep) = episode_id {
            query.push(("episode", ep));
        }
        let resp = self
            .client
            .get(format!("{}/api/items/{item_id}", self.base_url))
            .query(&query)
            .bearer_auth(token)
            .timeout(ME_TIMEOUT)
            .send()
            .await?
            .error_for_status()?
            .json::<AbsItemResponse>()
            .await?;
        let start = resp.start_position();
        Ok(resp.into_item(episode_id).map(|item| (item, start)))
    }

    /// `token: None` sends no Authorization header (for endpoints ABS serves without auth).
    pub async fn proxy_raw(
        &self,
        token: Option<&str>,
        method: reqwest::Method,
        url: &str,
        body: bytes::Bytes,
    ) -> Result<(u16, bytes::Bytes, Option<String>)> {
        let mut builder = self.client.request(method, url);
        match token {
            Some(t) => builder = builder.bearer_auth(t),
            // Unauthenticated requests are image fetches; the default Accept is JSON
            None => builder = builder.header(reqwest::header::ACCEPT, "image/*,*/*;q=0.8"),
        }
        if !body.is_empty() {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let resp = builder.send().await?;
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let bytes = resp.bytes().await?;
        Ok((status, bytes, content_type))
    }

    // --- Admin calls, made with the admin API key during SAML sign-in ---

    pub async fn list_users(&self, admin_key: &str) -> Result<Vec<AbsUserSummary>> {
        #[derive(serde::Deserialize)]
        struct Users {
            users: Vec<AbsUserSummary>,
        }
        let resp = self
            .client
            .get(format!("{}/api/users", self.base_url))
            .bearer_auth(admin_key)
            .send()
            .await?
            .error_for_status()?
            .json::<Users>()
            .await?;
        Ok(resp.users)
    }

    /// Mints an active API key that acts as `user_id` and expires after `expires_in_secs`.
    pub async fn create_api_key(
        &self,
        admin_key: &str,
        name: &str,
        user_id: &str,
        expires_in_secs: u64,
    ) -> Result<AbsApiKeyCreated> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Created {
            api_key: AbsApiKeyCreated,
        }
        let resp = self
            .client
            .post(format!("{}/api/api-keys", self.base_url))
            .bearer_auth(admin_key)
            // ABS creates keys inactive unless told otherwise.
            .json(&serde_json::json!({
                "name": name,
                "userId": user_id,
                "expiresIn": expires_in_secs,
                "isActive": true,
            }))
            .send()
            .await?
            .error_for_status()?
            .json::<Created>()
            .await?;
        Ok(resp.api_key)
    }

    pub async fn list_api_keys(&self, admin_key: &str) -> Result<Vec<AbsApiKey>> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Keys {
            api_keys: Vec<AbsApiKey>,
        }
        let resp = self
            .client
            .get(format!("{}/api/api-keys", self.base_url))
            .bearer_auth(admin_key)
            .send()
            .await?
            .error_for_status()?
            .json::<Keys>()
            .await?;
        Ok(resp.api_keys)
    }

    pub async fn delete_api_key(&self, admin_key: &str, key_id: &str) -> Result<()> {
        self.client
            .delete(format!("{}/api/api-keys/{}", self.base_url, key_id))
            .bearer_auth(admin_key)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}
