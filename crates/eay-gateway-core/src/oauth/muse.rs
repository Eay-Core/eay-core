//! Muse Code (Meta): device login whose token is exchanged for a Model API key.

use super::error::OAuthError;

use reqwest::Client;
use serde_json::{json, Value};

pub(super) const MUSE_CLIENT_ID: &str = "1031625952748946";
pub(super) const MUSE_DEVICE_URL: &str = "https://auth.meta.com/oidc/device/authorization/";
pub(super) const MUSE_TOKEN_URL: &str = "https://auth.meta.com/oidc/device/token/";
pub(super) const MUSE_KEY_URL: &str = "https://api.meta.ai/muse-code/key";

/// Muse chat uses a minted Model API key; the Meta token is kept so a re-mint needs no new login.
pub(super) async fn mint_muse_key(client: &Client, meta_token: &str) -> Result<Value, OAuthError> {
    let res = client
        .post(MUSE_KEY_URL)
        .header("Accept", "application/json")
        .header("x-api-version", "1.0.0")
        .bearer_auth(meta_token)
        .json(&json!({ "onboard": true }))
        .send()
        .await
        .map_err(OAuthError::transport("Muse Code"))?;
    let status = res.status();
    let j: Value = res.json().await.unwrap_or(json!({}));
    let action = j["action_url"].as_str().or(j["require_payment_action_url"].as_str()).map(|u| format!(" ({u})")).unwrap_or_default();
    if !status.is_success() {
        return Err(OAuthError::provider("Muse Code", format!("HTTP {status}{action}")));
    }
    match j["api_key"].as_str().filter(|_| j["is_subs_active"] != false) {
        Some(key) => Ok(
            json!({ "access_token": key, "refresh_token": meta_token, "email": j["user_email"].as_str().map(|e| e.trim().to_lowercase()) }),
        ),
        None => Err(OAuthError::provider("Muse Code", format!("subscription inactive{action}"))),
    }
}
