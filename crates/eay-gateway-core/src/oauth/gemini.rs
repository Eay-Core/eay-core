use super::error::OAuthError;
use crate::oauth::html::parse_callback_code_or_token;
use crate::oauth::{
    generate_pkce_challenge, generate_pkce_verifier, spawn_callback_listener, urlencoding_encode, OAuthManager, OAuthSession,
};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

const GOOGLE_REDIRECT_URI: &str = "http://localhost:54545/callback";

pub(crate) fn gemini_oauth_client_id(store: &GatewayStore) -> Option<String> {
    store
        .get_setting("gemini_oauth_client_id")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("GEMINI_OAUTH_CLIENT_ID").ok().filter(|s| !s.trim().is_empty()))
}

pub(crate) fn gemini_oauth_client_secret(store: &GatewayStore) -> String {
    store
        .get_setting("gemini_oauth_client_secret")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("GEMINI_OAUTH_CLIENT_SECRET").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_default()
}

pub async fn start_gemini_cli_flow(
    _client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    account_id: Option<String>,
) -> Result<Value, OAuthError> {
    let client_id = gemini_oauth_client_id(store).ok_or_else(|| {
        OAuthError::NotConfigured(
            "Gemini CLI login needs a Google OAuth client ID and secret. Add them below or in Gateway Connection settings first.".into(),
        )
    })?;

    let session_id = Uuid::new_v4().to_string();
    let verifier = generate_pkce_verifier();
    let challenge = generate_pkce_challenge(&verifier);

    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcloud-platform%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.email%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.profile&code_challenge={}&code_challenge_method=S256&access_type=offline&prompt=select_account%20consent&state={}",
        urlencoding_encode(&client_id),
        urlencoding_encode(GOOGLE_REDIRECT_URI),
        challenge,
        session_id
    );

    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "gemini-cli".to_string(),
        account_id: account_id.clone(),
        kind: "redirect".to_string(),
        code_verifier: Some(verifier),
        device_code: None,
        device_id: None,
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });

    spawn_callback_listener(54545, session_id.clone(), "gemini-cli".to_string(), _client.clone(), mgr.clone(), store.clone(), account_id);

    Ok(json!({
        "kind": "redirect",
        "session_id": session_id,
        "auth_url": auth_url,
        "redirect_uri": GOOGLE_REDIRECT_URI,
        "auto_callback": true
    }))
}

pub async fn complete_gemini_cli_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    callback_input: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    let session = mgr.get_session(session_id);
    let verifier = session.as_ref().and_then(|s| s.code_verifier.as_deref()).unwrap_or("");
    let client_id = gemini_oauth_client_id(store).unwrap_or_default();
    let client_secret = gemini_oauth_client_secret(store);

    let code = parse_callback_code_or_token(callback_input);

    let res = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("code", code.as_str()),
            ("code_verifier", verifier),
            ("grant_type", "authorization_code"),
            ("redirect_uri", GOOGLE_REDIRECT_URI),
        ])
        .send()
        .await
        .map_err(OAuthError::transport("Token request failed"))?;

    let body: Value = res.json().await.map_err(OAuthError::InvalidJson)?;

    if let Some(err) = body.get("error").and_then(|v| v.as_str()) {
        let desc = body.get("error_description").and_then(|v| v.as_str()).unwrap_or(err);
        return Err(OAuthError::provider("Google token error", desc));
    }

    let access_token = body.get("access_token").and_then(|v| v.as_str()).ok_or_else(|| OAuthError::missing("access_token", "Google"))?;

    let refresh_token = body.get("refresh_token").and_then(|v| v.as_str());
    let expires_in = body.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
    let expires_at =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64 + (expires_in * 1000);

    // Fetch user email
    let user_res = client.get("https://www.googleapis.com/oauth2/v2/userinfo").bearer_auth(access_token).send().await;

    let email = if let Ok(resp) = user_res {
        resp.json::<Value>().await.ok().and_then(|v| v.get("email").and_then(|e| e.as_str()).map(String::from))
    } else {
        None
    };

    let cred = json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "email": email,
        "expires_at": expires_at
    });

    store.update_or_save_account("gemini-cli", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;

    mgr.remove_session(session_id);
    Ok(())
}
