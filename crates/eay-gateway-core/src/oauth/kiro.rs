use super::error::OAuthError;
use crate::oauth::OAuthManager;
use reqwest::Client;
use serde_json::{json, Value};

const KIRO_DEFAULT_PROFILE_ARN: &str = "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";

pub async fn start_kiro_builder_id_flow(_client: &Client, _mgr: &OAuthManager, _account_id: Option<String>) -> Result<Value, OAuthError> {
    // Delegated to device flow handler
    super::start_device_flow(_client, _mgr, "kiro", _account_id).await
}

pub fn kiro_headers(r: reqwest::RequestBuilder, cred: &Value) -> reqwest::RequestBuilder {
    let tok = cred["access_token"].as_str().unwrap_or("");
    let mut r = r
        .bearer_auth(tok)
        .header("Content-Type", "application/json")
        .header("Accept", "application/vnd.amazon.eventstream")
        .header("User-Agent", "AWS-SDK-JS/3.0.0 kiro-ide/1.0.0")
        .header("X-Amz-User-Agent", "aws-sdk-js/3.0.0 kiro-ide/1.0.0")
        .header("Amz-Sdk-Request", "attempt=1; max=3")
        .header("Amz-Sdk-Invocation-Id", uuid::Uuid::new_v4().to_string())
        .header("x-amz-sso-bearer", tok)
        .header("x-amzn-kiro-agent-mode", "spec")
        .header("x-amzn-codewhisperer-machine-id", "kiro-desktop");
    if let Some(arn) = kiro_profile_arn(cred) {
        r = r.header("x-amzn-codewhisperer-profile-arn", arn);
    }
    r
}

pub fn kiro_profile_arn(cred: &Value) -> Option<&str> {
    cred["profile_arn"].as_str().filter(|a| !a.is_empty()).or(Some(KIRO_DEFAULT_PROFILE_ARN))
}

pub fn kiro_model_id(model: &str) -> String {
    let base = model.trim_end_matches("-agentic").trim_end_matches("-thinking");
    let parts: Vec<&str> = base.rsplitn(3, '-').collect();
    if parts.len() == 3
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && parts[1].chars().all(|c| c.is_ascii_digit())
        && base.starts_with("claude-")
    {
        return format!("{}-{}.{}", parts[2], parts[1], parts[0]);
    }
    base.to_string()
}

pub use crate::oauth::importers::import_kiro_from_ide;

// ----------------------------------------------------------------------------
// Kiro (AWS Builder ID device login, CodeWhisperer streaming API)
// Impersonates the Kiro IDE; may break or get the account flagged.
// ----------------------------------------------------------------------------
pub(crate) const KIRO_REGION: &str = "us-east-1";
pub(super) const KIRO_START_URL: &str = "https://view.awsapps.com/start";
pub(super) const KIRO_SOCIAL_REFRESH_URL: &str = "https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken";

pub(super) fn kiro_oidc(region: &str) -> String {
    format!("https://oidc.{region}.amazonaws.com")
}

/// Registers a throwaway public OIDC client; Builder ID needs one per login.
pub(super) async fn kiro_register_client(client: &Client, region: &str) -> Result<(String, String), OAuthError> {
    let r: Value = client
        .post(format!("{}/client/register", kiro_oidc(region)))
        .json(&json!({
            "clientName": "kiro-oauth-client",
            "clientType": "public",
            "scopes": ["codewhisperer:completions", "codewhisperer:analysis", "codewhisperer:conversations"],
            "grantTypes": ["urn:ietf:params:oauth:grant-type:device_code", "refresh_token"],
            "issuerUrl": "https://identitycenter.amazonaws.com/ssoins-722374e8c3c8e6c6",
        }))
        .send()
        .await
        .map_err(OAuthError::transport("Kiro"))?
        .json()
        .await
        .map_err(OAuthError::transport("Kiro"))?;
    match (r["clientId"].as_str(), r["clientSecret"].as_str()) {
        (Some(id), Some(sec)) => Ok((id.to_string(), sec.to_string())),
        _ => Err(OAuthError::provider(
            "Kiro",
            format!("client registration failed: {}", r["message"].as_str().or(r["error"].as_str()).unwrap_or("no client id")),
        )),
    }
}
