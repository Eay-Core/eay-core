use super::error::OAuthError;
use crate::oauth::html::parse_callback_code_or_token;

use crate::oauth::{
    extract_jwt_claims, generate_pkce_challenge, generate_pkce_verifier, post_form_json, spawn_callback_listener, urlencoding_encode,
    OAuthManager, OAuthSession,
};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const OPENAI_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const OPENAI_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";

pub async fn start_codex_pkce_flow(client: &Client, mgr: &OAuthManager, store: &GatewayStore, account_id: Option<String>) -> Value {
    let session_id = Uuid::new_v4().to_string();
    let verifier = generate_pkce_verifier();
    let challenge = generate_pkce_challenge(&verifier);

    let auth_url = format!(
        "https://auth.openai.com/oauth/authorize?response_type=code&client_id={}&redirect_uri={}&scope=openid%20profile%20email%20offline_access&code_challenge={}&code_challenge_method=S256&id_token_add_organizations=true&codex_cli_simplified_flow=true&originator=codex_cli_rs&state={}",
        OPENAI_CLIENT_ID,
        urlencoding_encode(OPENAI_REDIRECT_URI),
        challenge,
        session_id
    );

    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "codex".to_string(),
        account_id: account_id.clone(),
        kind: "redirect".to_string(),
        code_verifier: Some(verifier),
        device_code: None,
        device_id: None,
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });

    spawn_callback_listener(1455, session_id.clone(), "codex".to_string(), client.clone(), mgr.clone(), store.clone(), account_id);

    json!({
        "kind": "redirect",
        "session_id": session_id,
        "auth_url": auth_url,
        "redirect_uri": OPENAI_REDIRECT_URI,
        "auto_callback": true
    })
}

pub async fn complete_codex_pkce_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    callback_input: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    let session = mgr.get_session(session_id);
    let verifier = session.as_ref().and_then(|s| s.code_verifier.as_deref()).unwrap_or("");

    let token_or_code = parse_callback_code_or_token(callback_input);

    // Check if user directly pasted an access token (JWT or sess- token)
    // OpenAI auth codes are also long and dotted, so only a decodable JWT counts as a pasted token.
    if token_or_code.starts_with("sess-") || extract_jwt_claims(&token_or_code).is_some_and(|c| c["exp"].is_number()) {
        let claims = extract_jwt_claims(&token_or_code);
        let mut email = None;
        let mut account_id = None;
        let mut plan = "free".to_string();

        if let Some(ref c) = claims {
            email = c.get("email").and_then(|v| v.as_str()).map(String::from);
            if let Some(auth) = c.get("https://api.openai.com/auth") {
                account_id = auth.get("chatgpt_account_id").and_then(|v| v.as_str()).map(String::from);
                if let Some(p) = auth.get("chatgpt_plan_type").and_then(|v| v.as_str()) {
                    plan = p.to_string();
                }
            }
        }

        let cred = json!({
            "access_token": token_or_code,
            "account_id": account_id,
            "plan": plan,
            "email": email
        });

        store.update_or_save_account("codex", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;

        mgr.remove_session(session_id);
        return Ok(());
    }

    // Exchange auth code for tokens via OpenAI auth endpoint
    let d = post_form_json(
        client,
        "https://auth.openai.com/oauth/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", OPENAI_CLIENT_ID),
            ("code", &token_or_code),
            ("redirect_uri", OPENAI_REDIRECT_URI),
            ("code_verifier", verifier),
        ],
        &[],
    )
    .await?;

    if let Some(err) = d.get("error").and_then(|v| v.as_str()) {
        let desc = d.get("error_description").and_then(|v| v.as_str()).unwrap_or(err);
        return Err(OAuthError::provider("OpenAI token error", desc));
    }

    let access_token = d.get("access_token").and_then(|v| v.as_str()).ok_or_else(|| OAuthError::missing("access_token", "OpenAI token"))?;

    let refresh_token = d.get("refresh_token").and_then(|v| v.as_str());
    let id_token = d.get("id_token").and_then(|v| v.as_str());

    // Extract chatgpt_account_id, plan, and email from id_token or access_token
    let claims = id_token.and_then(extract_jwt_claims).or_else(|| extract_jwt_claims(access_token));

    let mut email = None;
    let mut account_id = None;
    let mut plan = "free".to_string();

    if let Some(ref c) = claims {
        email = c.get("email").and_then(|v| v.as_str()).map(String::from);
        if let Some(auth) = c.get("https://api.openai.com/auth") {
            account_id = auth.get("chatgpt_account_id").and_then(|v| v.as_str()).map(String::from);
            if let Some(p) = auth.get("chatgpt_plan_type").and_then(|v| v.as_str()) {
                plan = p.to_string();
            }
        }
    }

    let expires_in = d.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
    let expires_at =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64 + (expires_in * 1000);

    let cred = json!({
        "access_token": access_token,
        "refresh_token": refresh_token,
        "id_token": id_token,
        "account_id": account_id,
        "plan": plan,
        "email": email,
        "expires_at": expires_at
    });

    store.update_or_save_account("codex", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;

    mgr.remove_session(session_id);
    Ok(())
}
