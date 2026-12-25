use super::error::OAuthError;
use crate::oauth::html::parse_callback_code_or_token;
use crate::oauth::{
    extract_jwt_claims, generate_pkce_challenge, generate_pkce_verifier, spawn_callback_listener, urlencoding_encode, OAuthManager,
    OAuthSession,
};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_REDIRECT_URI: &str = "http://localhost:54545/callback";
const CLAUDE_AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
pub(super) const CLAUDE_TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";

pub async fn start_claude_pkce_flow(client: &Client, mgr: &OAuthManager, store: &GatewayStore, account_id: Option<String>) -> Value {
    let session_id = Uuid::new_v4().to_string();
    let verifier = generate_pkce_verifier();
    let challenge = generate_pkce_challenge(&verifier);

    let auth_url = format!(
        "{}?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        CLAUDE_AUTHORIZE_URL,
        CLAUDE_CLIENT_ID,
        urlencoding_encode(CLAUDE_REDIRECT_URI),
        urlencoding_encode("org:create_api_key user:profile user:inference"),
        challenge,
        session_id
    );

    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "claude".to_string(),
        account_id: account_id.clone(),
        kind: "redirect".to_string(),
        code_verifier: Some(verifier),
        device_code: None,
        device_id: None,
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });

    spawn_callback_listener(54545, session_id.clone(), "claude".to_string(), client.clone(), mgr.clone(), store.clone(), account_id);

    json!({
        "kind": "redirect",
        "session_id": session_id,
        "auth_url": auth_url,
        "redirect_uri": CLAUDE_REDIRECT_URI,
        "auto_callback": true
    })
}

pub async fn complete_claude_pkce_flow(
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

    let res = client
        .post(CLAUDE_TOKEN_URL)
        .header("Content-Type", "application/json")
        .json(&json!({
            "code": code,
            "state": session_id,
            "grant_type": "authorization_code",
            "client_id": CLAUDE_CLIENT_ID,
            "redirect_uri": CLAUDE_REDIRECT_URI,
            "code_verifier": verifier
        }))
        .send()
        .await
        .map_err(OAuthError::transport("Failed to reach Anthropic token endpoint"))?;

    let body: Value = res.json().await.map_err(OAuthError::InvalidJson)?;

    if let Some(err) = body.get("error").and_then(|v| v.as_str()) {
        let desc = body.get("error_description").and_then(|v| v.as_str()).unwrap_or(err);
        return Err(OAuthError::provider("Claude OAuth error", desc));
    }

    let access_token = body.get("access_token").and_then(|v| v.as_str()).ok_or_else(|| OAuthError::missing("access_token", "Claude"))?;

    let refresh_token = body.get("refresh_token").and_then(|v| v.as_str());
    let expires_in = body.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
    let expires_at =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64 + (expires_in * 1000);

    let claims = extract_jwt_claims(access_token);
    let email = claims.as_ref().and_then(|c| c.get("email").and_then(|v| v.as_str())).map(String::from);

    let cred = json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "email": email,
        "expires_at": expires_at,
        "plan": claude_plan(client, access_token).await,
    });

    store.update_or_save_account("claude", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;

    mgr.remove_session(session_id);
    Ok(())
}

/// The account's subscription, such as `max`. None if Anthropic does not say.
pub(super) async fn claude_plan(client: &Client, access_token: &str) -> Option<String> {
    let request = client
        .get("https://api.anthropic.com/api/oauth/profile")
        .bearer_auth(access_token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .timeout(Duration::from_secs(10));
    plan_of(&request.send().await.ok()?.json().await.ok()?)
}

fn plan_of(profile: &Value) -> Option<String> {
    profile["organization"]["organization_type"].as_str()?.strip_prefix("claude_").map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_comes_from_the_type_of_organization() {
        assert_eq!(plan_of(&json!({ "organization": { "organization_type": "claude_max" } })).as_deref(), Some("max"));
        assert_eq!(plan_of(&json!({ "error": { "type": "authentication_error" } })), None);
    }
}
