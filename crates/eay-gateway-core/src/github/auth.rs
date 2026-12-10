use super::*;
use crate::store::GatewayStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredGitHubAuth {
    pub(super) token: String,
    pub(super) login: String,
    pub(super) name: Option<String>,
    pub(super) avatar_url: Option<String>,
    pub(super) auth_method: String,
    pub(super) scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubStatus {
    pub connected: bool,
    pub login: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub auth_method: Option<String>,
    pub scopes: Vec<String>,
    pub client_id_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceFlowStart {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

pub(super) fn default_client_id() -> Option<String> {
    if let Ok(env_id) = std::env::var("EAY_GITHUB_CLIENT_ID") {
        let trimmed = env_id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    Some(DEFAULT_GITHUB_CLIENT_ID.to_string())
}

pub(super) fn resolve_client_id(override_id: Option<&str>) -> Result<String, String> {
    if let Some(id) = override_id.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(id.to_string());
    }
    default_client_id().ok_or_else(|| {
        "GitHub OAuth Client ID is not configured. Set EAY_GITHUB_CLIENT_ID, pass a client_id, or use Import from gh CLI / Personal Access Token.".to_string()
    })
}

pub(super) fn load_auth(store: &GatewayStore) -> Option<StoredGitHubAuth> {
    let raw = store.get_setting(SETTING_KEY)?;
    if raw.trim().is_empty() {
        return None;
    }
    let decrypted = store.cipher.decrypt(&raw).ok()?;
    serde_json::from_str::<StoredGitHubAuth>(&decrypted).ok()
}

pub(super) fn save_auth(store: &GatewayStore, auth: &StoredGitHubAuth) -> Result<(), String> {
    let json_str = serde_json::to_string(auth).map_err(|e| format!("Failed to serialize GitHub auth: {e}"))?;
    let encrypted = store.cipher.encrypt(&json_str)?;
    store.set_setting(SETTING_KEY, &encrypted)
}

pub fn disconnect(store: &GatewayStore) -> Result<(), String> {
    store.set_setting(SETTING_KEY, "")
}

pub fn status(store: &GatewayStore) -> GitHubStatus {
    let client_id_configured = default_client_id().is_some();
    match load_auth(store) {
        Some(auth) => GitHubStatus {
            connected: true,
            login: Some(auth.login),
            name: auth.name,
            avatar_url: auth.avatar_url,
            auth_method: Some(auth.auth_method),
            scopes: auth.scopes,
            client_id_configured,
        },
        None => GitHubStatus {
            connected: false,
            login: None,
            name: None,
            avatar_url: None,
            auth_method: None,
            scopes: Vec::new(),
            client_id_configured,
        },
    }
}

pub async fn connect_with_token(store: &GatewayStore, token: &str, auth_method: &str) -> Result<GitHubStatus, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("GitHub token cannot be empty.".to_string());
    }
    let client = http_client()?;
    let resp = client
        .get("https://api.github.com/user")
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach GitHub API: {e}"))?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        return Err(format!("GitHub rejected the token (HTTP {code}). Check token validity and scopes."));
    }

    let scopes: Vec<String> = resp
        .headers()
        .get("x-oauth-scopes")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    let body: Value = resp.json().await.map_err(|e| format!("Invalid GitHub user response: {e}"))?;
    let login = body.get("login").and_then(Value::as_str).ok_or_else(|| "GitHub response missing login field.".to_string())?.to_string();
    let name = body.get("name").and_then(Value::as_str).map(str::to_string);
    let avatar_url = body.get("avatar_url").and_then(Value::as_str).map(str::to_string);

    let stored = StoredGitHubAuth { token: token.to_string(), login, name, avatar_url, auth_method: auth_method.to_string(), scopes };
    save_auth(store, &stored)?;
    Ok(status(store))
}

pub async fn import_from_gh_cli(store: &GatewayStore) -> Result<GitHubStatus, String> {
    let output = tokio::task::spawn_blocking(|| Command::new("gh").args(["auth", "token"]).output())
        .await
        .map_err(|e| format!("Failed to invoke gh CLI: {e}"))?
        .map_err(|e| format!("GitHub CLI (gh) not found or failed to run: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "GitHub CLI is not signed in. Run `gh auth login` first.".to_string()
        } else {
            format!("gh auth token failed: {stderr}")
        });
    }

    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    connect_with_token(store, &token, "gh_cli").await
}

pub async fn start_device_flow(client_id_override: Option<&str>) -> Result<DeviceFlowStart, String> {
    let client_id = resolve_client_id(client_id_override)?;
    let client = http_client()?;
    let resp = client
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .form(&[("client_id", client_id.as_str())])
        .send()
        .await
        .map_err(|e| format!("Failed to start GitHub Device Flow: {e}"))?;

    let body: Value = resp.json().await.map_err(|e| format!("Invalid GitHub device response: {e}"))?;
    if let Some(err) = body.get("error_description").or_else(|| body.get("error")).and_then(Value::as_str) {
        return Err(format!("GitHub Device Flow error: {err}"));
    }

    Ok(DeviceFlowStart {
        device_code: body.get("device_code").and_then(Value::as_str).unwrap_or_default().to_string(),
        user_code: body.get("user_code").and_then(Value::as_str).unwrap_or_default().to_string(),
        verification_uri: body.get("verification_uri").and_then(Value::as_str).unwrap_or("https://github.com/login/device").to_string(),
        expires_in: body.get("expires_in").and_then(Value::as_u64).unwrap_or(900),
        interval: body.get("interval").and_then(Value::as_u64).unwrap_or(5),
    })
}

pub async fn poll_device_flow(store: &GatewayStore, client_id_override: Option<&str>, device_code: &str) -> Result<Value, String> {
    let client_id = resolve_client_id(client_id_override)?;
    let client = http_client()?;
    let resp = client
        .post("https://github.com/login/oauth/access_token")
        .header("Accept", "application/json")
        .form(&[
            ("client_id", client_id.as_str()),
            ("device_code", device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
        .send()
        .await
        .map_err(|e| format!("Failed to poll GitHub Device Flow: {e}"))?;

    let body: Value = resp.json().await.map_err(|e| format!("Invalid GitHub poll response: {e}"))?;
    if let Some(token) = body.get("access_token").and_then(Value::as_str) {
        let st = connect_with_token(store, token, "oauth_device").await?;
        return Ok(json!({ "status": "connected", "github": st }));
    }

    let err_code = body.get("error").and_then(Value::as_str).unwrap_or("authorization_pending");
    match err_code {
        "authorization_pending" => Ok(json!({ "status": "pending" })),
        "slow_down" => Ok(json!({ "status": "slow_down", "interval": body.get("interval").and_then(Value::as_u64).unwrap_or(10) })),
        "expired_token" => Err("Device code expired. Start sign-in again.".to_string()),
        "access_denied" => Err("Authorization was cancelled on GitHub.".to_string()),
        other => Err(format!("GitHub OAuth error: {other}")),
    }
}
