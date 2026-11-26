use super::error::OAuthError;
use crate::oauth::html::parse_callback_code_or_token;
use crate::oauth::{OAuthManager, OAuthSession};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const GITHUB_COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";

pub async fn start_copilot_device_flow(client: &Client, mgr: &OAuthManager, account_id: Option<String>) -> Result<Value, OAuthError> {
    let res = client
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .header("User-Agent", "GitHubCopilotChat/0.24.1")
        .json(&json!({
            "client_id": GITHUB_COPILOT_CLIENT_ID,
            "scope": "read:user"
        }))
        .send()
        .await
        .map_err(OAuthError::transport("Request failed"))?;

    let body: Value = res.json().await.map_err(OAuthError::InvalidJson)?;

    let device_code = body.get("device_code").and_then(|v| v.as_str()).ok_or_else(|| OAuthError::missing("device_code", "GitHub"))?;

    let user_code = body.get("user_code").and_then(|v| v.as_str()).ok_or_else(|| OAuthError::missing("user_code", "GitHub"))?;

    let verification_uri = body.get("verification_uri").and_then(|v| v.as_str()).unwrap_or("https://github.com/login/device");

    let interval = body.get("interval").and_then(|v| v.as_u64()).unwrap_or(5);
    let expires_in = body.get("expires_in").and_then(|v| v.as_u64()).unwrap_or(900);

    let session_id = uuid::Uuid::new_v4().to_string();

    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "copilot".to_string(),
        account_id,
        kind: "device".to_string(),
        code_verifier: None,
        device_code: Some(device_code.to_string()),
        device_id: None,
        interval,
        expires_at: Instant::now() + Duration::from_secs(expires_in),
    });

    Ok(json!({
        "session_id": session_id,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "expires_in": expires_in,
        "interval": interval
    }))
}

pub async fn poll_copilot_device_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    target_account_id: Option<&str>,
) -> Result<Value, OAuthError> {
    let session = mgr.get_session(session_id).ok_or(OAuthError::SessionNotFound)?;

    let device_code = session.device_code.as_ref().ok_or(OAuthError::InvalidInput("No device code for session"))?;

    let res = client
        .post("https://github.com/login/oauth/access_token")
        .header("Accept", "application/json")
        .header("User-Agent", "GitHubCopilotChat/0.24.1")
        .json(&json!({
            "client_id": GITHUB_COPILOT_CLIENT_ID,
            "device_code": device_code,
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code"
        }))
        .send()
        .await
        .map_err(OAuthError::transport("Poll request failed"))?;

    let body: Value = res.json().await.map_err(OAuthError::InvalidJson)?;

    if let Some(err) = body.get("error").and_then(|v| v.as_str()) {
        match err {
            "authorization_pending" => return Ok(json!({ "status": "pending" })),
            "slow_down" => {
                let interval = body.get("interval").and_then(|v| v.as_u64()).unwrap_or(5);
                mgr.slow_down(session_id, interval);
                return Ok(json!({ "status": "slow_down", "interval": interval }));
            }
            "expired_token" => {
                mgr.remove_session(session_id);
                return Err(OAuthError::DeviceCodeExpired);
            }
            "access_denied" => {
                mgr.remove_session(session_id);
                return Err(OAuthError::AccessDenied);
            }
            other => return Err(OAuthError::provider("GitHub", format!("OAuth error: {other}"))),
        }
    }

    if let Some(token) = body.get("access_token").and_then(|v| v.as_str()) {
        let (email, plan) = fetch_copilot_user_info(client, token).await.unwrap_or((None, None));

        let cred = json!({
            "access_token": token,
            "token": token,
            "email": email,
            "plan": plan
        });

        let target_account_id = target_account_id.or(session.account_id.as_deref());
        store.update_or_save_account("copilot", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;

        mgr.remove_session(session_id);

        return Ok(json!({
            "status": "success",
            "access_token": token,
            "email": email,
            "plan": plan
        }));
    }

    Ok(json!({ "status": "pending" }))
}

async fn fetch_copilot_user_info(client: &Client, token: &str) -> Result<(Option<String>, Option<String>), OAuthError> {
    let res = client
        .get("https://api.github.com/user")
        .header("Authorization", format!("token {token}"))
        .header("User-Agent", "GitHubCopilotChat/0.24.1")
        .send()
        .await
        .map_err(OAuthError::transport("Failed to fetch GitHub user"))?;

    let body: Value = res.json().await.map_err(OAuthError::InvalidJson)?;
    let email = body.get("email").and_then(|v| v.as_str()).or_else(|| body.get("login").and_then(|v| v.as_str())).map(String::from);

    let plan_res = client
        .get("https://api.github.com/copilot_internal/v2/token")
        .header("Authorization", format!("token {token}"))
        .header("User-Agent", "GitHubCopilotChat/0.24.1")
        .send()
        .await;

    let plan = if let Ok(resp) = plan_res {
        let pb: Value = resp.json().await.unwrap_or(json!({}));
        pb.get("sku").and_then(|v| v.as_str()).map(String::from)
    } else {
        None
    };

    Ok((email, plan))
}

pub async fn complete_copilot_token_flow(
    client: &Client,
    store: &GatewayStore,
    input_str: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    let token = parse_callback_code_or_token(input_str);
    if token.is_empty() {
        return Err(OAuthError::InvalidInput("Provided token was empty"));
    }

    let (email, plan) = fetch_copilot_user_info(client, &token).await.unwrap_or((None, None));

    let cred = json!({
        "access_token": token,
        "token": token,
        "email": email,
        "plan": plan
    });

    store.update_or_save_account("copilot", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;

    Ok(())
}
