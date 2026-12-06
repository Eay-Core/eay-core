//! OpenCode Console OAuth 2.0 Device Authorization flow (RFC 8628) and inference request builders.
//! Matches OpenCode CLI (`opencode-cli`) against `https://opencode.ai/console/auth/device/*`.

use super::error::OAuthError;
use super::{extract_jwt_claims, now_ms, OAuthManager, OAuthSession};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const OPENCODE_CLIENT_ID: &str = "opencode-cli";
pub const OPENCODE_CONSOLE_ORIGIN: &str = "https://opencode.ai";
pub const OPENCODE_CONSOLE_BASE: &str = "https://opencode.ai/console";
pub const OPENCODE_DEVICE_CODE_URL: &str = "https://opencode.ai/console/auth/device/code";
pub const OPENCODE_DEVICE_TOKEN_URL: &str = "https://opencode.ai/console/auth/device/token";
pub const OPENCODE_API_BASE: &str = "https://opencode.ai/zen/v1";
const OPENCODE_UA: &str = "opencode/2.4.4";

fn resolve_verification_uri(raw: Option<&str>, user_code: &str) -> String {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) if u.starts_with("https://") || u.starts_with("http://") => u.to_string(),
        Some(u) if u.starts_with('/') => format!("{OPENCODE_CONSOLE_ORIGIN}{u}"),
        Some(u) => format!("{OPENCODE_CONSOLE_BASE}/{u}"),
        None => format!("{OPENCODE_CONSOLE_BASE}/device?user_code={user_code}&client_id={OPENCODE_CLIENT_ID}"),
    }
}

pub async fn start_opencode_device_flow(client: &Client, mgr: &OAuthManager, account_id: Option<String>) -> Result<Value, OAuthError> {
    let res = client
        .post(OPENCODE_DEVICE_CODE_URL)
        .header("Accept", "application/json")
        .header("User-Agent", OPENCODE_UA)
        .json(&json!({
            "client_id": OPENCODE_CLIENT_ID,
            "supports_org_scope": true,
        }))
        .send()
        .await
        .map_err(OAuthError::transport("OpenCode"))?;

    let status = res.status();
    let d: Value = res.json().await.unwrap_or(json!({}));
    if !status.is_success() {
        let detail = d["error_description"].as_str().or(d["message"].as_str()).or(d["error"].as_str()).map(String::from);
        return Err(OAuthError::UpstreamStatus { who: "OpenCode device authorization".to_string(), status: status.as_u16(), detail });
    }

    let device_code = d["device_code"].as_str().unwrap_or("").to_string();
    if device_code.is_empty() {
        return Err(OAuthError::provider("OpenCode", "device authorization response is missing device_code".to_string()));
    }
    let user_code = d["user_code"].as_str().unwrap_or("").to_string();
    let verification_uri = resolve_verification_uri(d["verification_uri_complete"].as_str().or(d["verification_uri"].as_str()), &user_code);
    let interval = d["interval"].as_u64().unwrap_or(5);
    let expires_in = d["expires_in"].as_u64().unwrap_or(600);
    let session_id = Uuid::new_v4().to_string();

    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "opencode".to_string(),
        account_id,
        kind: "device".to_string(),
        code_verifier: None,
        device_code: Some(device_code),
        device_id: None,
        interval,
        expires_at: Instant::now() + Duration::from_secs(expires_in),
    });

    Ok(json!({
        "kind": "device",
        "session_id": session_id,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "interval": interval,
        "expires_in": expires_in,
    }))
}

pub async fn poll_opencode_device_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
) -> Result<Value, OAuthError> {
    let session = mgr.get_session(session_id).ok_or(OAuthError::SessionNotFound)?;
    if !mgr.poll_allowed(session_id) {
        return Ok(json!({ "status": "pending" }));
    }
    let device_code = session.device_code.clone().unwrap_or_default();

    let res = client
        .post(OPENCODE_DEVICE_TOKEN_URL)
        .header("Accept", "application/json")
        .header("User-Agent", OPENCODE_UA)
        .json(&json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": device_code,
            "client_id": OPENCODE_CLIENT_ID,
        }))
        .send()
        .await
        .map_err(OAuthError::transport("OpenCode"))?;

    let status = res.status();
    let body: Value = res.json().await.unwrap_or(json!({}));

    match body.get("error").and_then(|v| v.as_str()) {
        Some("authorization_pending") => return Ok(json!({ "status": "pending" })),
        Some("slow_down") => {
            let interval = body["interval"].as_u64().unwrap_or(session.interval + 5);
            mgr.slow_down(session_id, interval);
            return Ok(json!({ "status": "pending", "interval": interval }));
        }
        Some("expired_token") => {
            mgr.remove_session(session_id);
            return Ok(json!({ "status": "expired", "error": "Login timed out. Please try again." }));
        }
        Some(err) => {
            mgr.remove_session(session_id);
            let desc = body.get("error_description").and_then(|v| v.as_str()).unwrap_or(err);
            return Err(OAuthError::provider("OpenCode OAuth error", desc));
        }
        None => {}
    }

    if !status.is_success() {
        return Err(OAuthError::UpstreamStatus {
            who: "OpenCode device token".to_string(),
            status: status.as_u16(),
            detail: body["message"].as_str().map(String::from),
        });
    }

    let access_token = body.get("access_token").and_then(|v| v.as_str()).ok_or_else(|| OAuthError::missing("access_token", "OpenCode"))?;
    let refresh_token = body.get("refresh_token").and_then(|v| v.as_str());
    let expires_in = body.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
    let expires_at = now_ms() + (expires_in * 1000);

    let claims = extract_jwt_claims(access_token);
    let email = claims.as_ref().and_then(|c| c["email"].as_str()).map(String::from);
    let account_id = claims.as_ref().and_then(|c| c["sub"].as_str().or(c["account_id"].as_str())).map(String::from);
    let org_id = body
        .get("org_id")
        .and_then(|v| v.as_str())
        .or_else(|| claims.as_ref().and_then(|c| c["org_id"].as_str().or(c["orgID"].as_str())))
        .map(String::from);

    let cred = json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "email": email,
        "account_id": account_id,
        "org_id": org_id,
        "server": OPENCODE_CONSOLE_BASE,
        "expires_at": expires_at,
    });

    store.update_or_save_account("opencode", &cred, None, email.as_deref(), session.account_id.as_deref()).map_err(OAuthError::Store)?;
    mgr.remove_session(session_id);
    Ok(json!({ "status": "done" }))
}

pub async fn refresh_opencode_token(client: &Client, refresh_token: &str) -> Result<Value, OAuthError> {
    let res = client
        .post(OPENCODE_DEVICE_TOKEN_URL)
        .header("Accept", "application/json")
        .header("User-Agent", OPENCODE_UA)
        .json(&json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": OPENCODE_CLIENT_ID,
        }))
        .send()
        .await
        .map_err(OAuthError::transport("OpenCode refresh"))?;

    let status = res.status();
    let body: Value = res.json().await.unwrap_or(json!({}));
    if !status.is_success() && body.get("error").is_none() {
        return Err(OAuthError::UpstreamStatus {
            who: "OpenCode refresh".to_string(),
            status: status.as_u16(),
            detail: body["message"].as_str().map(String::from),
        });
    }
    Ok(body)
}

pub fn chat_request(client: &Client, cred: &Value, openai_body: &Value) -> (reqwest::RequestBuilder, &'static str) {
    let tok = cred["access_token"].as_str().unwrap_or("");
    let mut r = client
        .post(format!("{OPENCODE_API_BASE}/chat/completions"))
        .bearer_auth(tok)
        .header("Accept", "text/event-stream")
        .header("User-Agent", OPENCODE_UA)
        .json(openai_body);
    if let Some(org) = cred["org_id"].as_str().filter(|s| !s.is_empty()) {
        r = r.header("x-opencode-org-id", org);
    }
    (r, "openai")
}

pub fn models_request(client: &Client, cred: &Value) -> reqwest::RequestBuilder {
    let tok = cred["access_token"].as_str().unwrap_or("");
    let mut r = client.get(format!("{OPENCODE_API_BASE}/models")).bearer_auth(tok).header("User-Agent", OPENCODE_UA);
    if let Some(org) = cred["org_id"].as_str().filter(|s| !s.is_empty()) {
        r = r.header("x-opencode-org-id", org);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_and_models_requests_target_opencode_zen_with_org_header() {
        let client = Client::new();
        let cred = json!({ "access_token": "tok_test", "org_id": "org_123" });
        let (chat_builder, fmt) = chat_request(&client, &cred, &json!({ "model": "big-pickle", "messages": [] }));
        assert_eq!(fmt, "openai");
        let chat_req = chat_builder.build().unwrap();
        assert_eq!(chat_req.url().as_str(), "https://opencode.ai/zen/v1/chat/completions");
        assert_eq!(chat_req.headers().get("x-opencode-org-id").unwrap(), "org_123");

        let models_req = models_request(&client, &cred).build().unwrap();
        assert_eq!(models_req.url().as_str(), "https://opencode.ai/zen/v1/models");
        assert_eq!(models_req.headers().get("x-opencode-org-id").unwrap(), "org_123");
    }

    #[test]
    fn resolve_verification_uri_handles_relative_console_paths() {
        assert_eq!(
            resolve_verification_uri(Some("/console/device?user_code=ABCD-1234&client_id=opencode-cli"), "ABCD-1234"),
            "https://opencode.ai/console/device?user_code=ABCD-1234&client_id=opencode-cli"
        );
        assert_eq!(
            resolve_verification_uri(Some("https://opencode.ai/console/device?user_code=ABCD-1234"), "ABCD-1234"),
            "https://opencode.ai/console/device?user_code=ABCD-1234"
        );
        assert_eq!(
            resolve_verification_uri(None, "ABCD-1234"),
            "https://opencode.ai/console/device?user_code=ABCD-1234&client_id=opencode-cli"
        );
    }
}
