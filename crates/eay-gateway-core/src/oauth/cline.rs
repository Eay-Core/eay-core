use super::error::OAuthError;
use crate::oauth::{now_ms, spawn_callback_listener, urlencoding_encode, OAuthManager, OAuthSession};
use crate::store::GatewayStore;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const CLINE_CLIENT_ID: &str = "cline-vscode";
pub const CLINE_REDIRECT_PORT: u16 = 54546;
pub const CLINE_API: &str = "https://api.cline.bot/api/v1";

/// Cline's WorkOS JWTs must be sent as `workos:<jwt>`.
pub fn cline_bearer(tok: &str) -> String {
    if tok.starts_with("eyJ") {
        format!("workos:{tok}")
    } else {
        tok.to_string()
    }
}

/// ISO-8601 `expiresAt` -> epoch ms.
pub fn iso_to_ms(v: &Value) -> Option<i64> {
    v.as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp_millis())
}

pub async fn start_cline_flow(client: &Client, mgr: &OAuthManager, store: &GatewayStore, account_id: Option<String>) -> Value {
    let session_id = Uuid::new_v4().to_string();
    let redirect = format!("http://localhost:{CLINE_REDIRECT_PORT}/callback");
    let enc = urlencoding_encode(&redirect);
    let auth_url = format!("{CLINE_API}/auth/authorize?client_type=extension&callback_url={enc}&redirect_uri={enc}");
    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "cline".into(),
        account_id: account_id.clone(),
        kind: "redirect".into(),
        code_verifier: None,
        device_code: None,
        device_id: None,
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });
    spawn_callback_listener(
        CLINE_REDIRECT_PORT,
        session_id.clone(),
        "cline".into(),
        client.clone(),
        mgr.clone(),
        store.clone(),
        account_id,
    );
    json!({ "kind": "redirect", "session_id": session_id, "auth_url": auth_url, "redirect_uri": redirect, "auto_callback": true })
}

pub async fn complete_cline_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    code: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    // The code is usually base64 JSON with the tokens inline; otherwise exchange it.
    let inline = URL_SAFE_NO_PAD
        .decode(code.trim_end_matches('='))
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(code))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(|v| v["accessToken"].is_string());
    let d = match inline {
        Some(v) => v,
        None => {
            let redirect = format!("http://localhost:{CLINE_REDIRECT_PORT}/callback");
            let r: Value = client
                .post(format!("{CLINE_API}/auth/token"))
                .json(&json!({ "grant_type": "authorization_code", "code": code, "client_type": "extension", "redirect_uri": redirect }))
                .send()
                .await
                .map_err(OAuthError::transport("Cline"))?
                .json()
                .await
                .map_err(OAuthError::transport("Cline"))?;
            let data = if r["data"].is_object() { r["data"].clone() } else { r };
            if !data["accessToken"].is_string() {
                return Err(OAuthError::provider(
                    "Cline",
                    format!("token exchange failed: {}", data["error"].as_str().or(data["message"].as_str()).unwrap_or("no access token")),
                ));
            }
            data
        }
    };
    let email = d["email"].as_str().or(d["userInfo"]["email"].as_str()).map(String::from);
    let cred = json!({
        "access_token": d["accessToken"], "refresh_token": d["refreshToken"],
        "expires_at": d["expiresIn"].as_i64().map(|s| now_ms() + s * 1000), "email": email,
    });
    store.update_or_save_account("cline", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;
    mgr.remove_session(session_id);
    Ok(())
}
