//! OpenCode Console OAuth 2.0 (PKCE S256) flow and inference request builders.
//! Discovery: `https://opencode.ai/console/.well-known/oauth-authorization-server`
//! Client metadata (CIMD): `https://opencode.ai/oauth/opencode/client.json`

use super::device::post_form_json;
use super::error::OAuthError;
use super::html::parse_callback_code_or_token;
use super::{
    extract_jwt_claims, generate_pkce_challenge, generate_pkce_verifier, now_ms, spawn_callback_listener, urlencoding_encode,
    OAuthManager, OAuthSession,
};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const OPENCODE_CLIENT_ID: &str = "https://opencode.ai/oauth/opencode/client.json";
pub const OPENCODE_AUTHORIZE_URL: &str = "https://opencode.ai/console/oauth/authorize";
pub const OPENCODE_TOKEN_URL: &str = "https://opencode.ai/console/auth/oauth/token";
pub const OPENCODE_API_BASE: &str = "https://opencode.ai/zen/v1";
const OPENCODE_PORT: u16 = 54549;
const OPENCODE_REDIRECT_URI: &str = "http://127.0.0.1:54549/callback";
const OPENCODE_UA: &str = "opencode/2.4.4";

pub async fn start_opencode_pkce_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    account_id: Option<String>,
) -> Value {
    let session_id = Uuid::new_v4().to_string();
    let verifier = generate_pkce_verifier();
    let challenge = generate_pkce_challenge(&verifier);

    let auth_url = format!(
        "{}?client_id={}&response_type=code&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state={}",
        OPENCODE_AUTHORIZE_URL,
        urlencoding_encode(OPENCODE_CLIENT_ID),
        urlencoding_encode(OPENCODE_REDIRECT_URI),
        challenge,
        session_id
    );

    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "opencode".to_string(),
        account_id: account_id.clone(),
        kind: "redirect".to_string(),
        code_verifier: Some(verifier),
        device_code: None,
        device_id: None,
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });

    spawn_callback_listener(
        OPENCODE_PORT,
        session_id.clone(),
        "opencode".to_string(),
        client.clone(),
        mgr.clone(),
        store.clone(),
        account_id,
    );

    json!({
        "kind": "redirect",
        "session_id": session_id,
        "auth_url": auth_url,
        "redirect_uri": OPENCODE_REDIRECT_URI,
        "auto_callback": true
    })
}

pub async fn complete_opencode_pkce_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    callback_input: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    let session = mgr.get_session(session_id);
    let verifier = session.as_ref().and_then(|s| s.code_verifier.as_deref()).unwrap_or("");
    let code = parse_callback_code_or_token(callback_input);

    let body = post_form_json(
        client,
        OPENCODE_TOKEN_URL,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", OPENCODE_CLIENT_ID),
            ("redirect_uri", OPENCODE_REDIRECT_URI),
            ("code_verifier", verifier),
        ],
        &[],
    )
    .await?;

    if let Some(err) = body.get("error").and_then(|v| v.as_str()) {
        let desc = body.get("error_description").and_then(|v| v.as_str()).unwrap_or(err);
        return Err(OAuthError::provider("OpenCode OAuth error", desc));
    }

    let access_token = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| OAuthError::missing("access_token", "OpenCode"))?;
    let refresh_token = body.get("refresh_token").and_then(|v| v.as_str());
    let expires_in = body.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
    let expires_at = now_ms() + (expires_in * 1000);

    let claims = extract_jwt_claims(access_token);
    let email = claims.as_ref().and_then(|c| c["email"].as_str()).map(String::from);
    let account_id = claims.as_ref().and_then(|c| c["sub"].as_str().or(c["account_id"].as_str())).map(String::from);
    let org_id = claims.as_ref().and_then(|c| c["org_id"].as_str().or(c["orgID"].as_str())).map(String::from);

    let cred = json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "email": email,
        "account_id": account_id,
        "org_id": org_id,
        "server": "https://opencode.ai/console",
        "expires_at": expires_at,
    });

    store
        .update_or_save_account("opencode", &cred, None, email.as_deref(), target_account_id)
        .map_err(OAuthError::Store)?;

    mgr.remove_session(session_id);
    Ok(())
}

pub async fn refresh_opencode_token(client: &Client, refresh_token: &str) -> Result<Value, OAuthError> {
    post_form_json(
        client,
        OPENCODE_TOKEN_URL,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", OPENCODE_CLIENT_ID),
        ],
        &[],
    )
    .await
}

pub fn chat_request(
    client: &Client,
    cred: &Value,
    openai_body: &Value,
) -> (reqwest::RequestBuilder, &'static str) {
    let tok = cred["access_token"].as_str().unwrap_or("");
    let mut r = client
        .post(format!("{OPENCODE_API_BASE}/chat/completions"))
        .bearer_auth(tok)
        .header("Accept", "text/event-stream")
        .header("User-Agent", OPENCODE_UA)
        .json(openai_body);
    if let Some(org) = cred["org_id"].as_str().filter(|s| !s.is_empty()) {
        r = r.header("x-opencode-org", org);
    }
    (r, "openai")
}

pub fn models_request(client: &Client, cred: &Value) -> reqwest::RequestBuilder {
    let tok = cred["access_token"].as_str().unwrap_or("");
    let mut r = client
        .get(format!("{OPENCODE_API_BASE}/models"))
        .bearer_auth(tok)
        .header("User-Agent", OPENCODE_UA);
    if let Some(org) = cred["org_id"].as_str().filter(|s| !s.is_empty()) {
        r = r.header("x-opencode-org", org);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::GatewayStore;

    #[test]
    fn chat_and_models_requests_target_opencode_zen_with_org_header() {
        let client = Client::new();
        let cred = json!({ "access_token": "tok_test", "org_id": "org_123" });
        let (chat_builder, fmt) = chat_request(&client, &cred, &json!({ "model": "big-pickle", "messages": [] }));
        assert_eq!(fmt, "openai");
        let chat_req = chat_builder.build().unwrap();
        assert_eq!(chat_req.url().as_str(), "https://opencode.ai/zen/v1/chat/completions");
        assert_eq!(chat_req.headers().get("x-opencode-org").unwrap(), "org_123");

        let models_req = models_request(&client, &cred).build().unwrap();
        assert_eq!(models_req.url().as_str(), "https://opencode.ai/zen/v1/models");
        assert_eq!(models_req.headers().get("x-opencode-org").unwrap(), "org_123");
    }

    #[tokio::test]
    async fn pkce_flow_uses_official_console_authorize_and_cimd_client_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::new(dir.path()).unwrap();
        let mgr = OAuthManager::new();
        let client = Client::new();
        let out = start_opencode_pkce_flow(&client, &mgr, &store, None).await;
        let url = out["auth_url"].as_str().unwrap();
        assert!(url.starts_with(OPENCODE_AUTHORIZE_URL), "{url}");
        assert!(url.contains("code_challenge_method=S256"), "{url}");
        assert!(url.contains("client_id=https%3A%2F%2Fopencode.ai%2Foauth%2Fopencode%2Fclient.json"), "{url}");
        assert_eq!(out["kind"], "redirect");
        assert_eq!(out["auto_callback"], true);
    }
}
