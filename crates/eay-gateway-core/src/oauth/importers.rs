use super::error::OAuthError;
use crate::oauth::extract_jwt_claims;
use crate::store::GatewayStore;
use serde_json::{json, Value};

const KIRO_REGION: &str = "us-east-1";

/// Imports the login the Codex CLI keeps in ~/.codex/auth.json (`codex login`), including its
/// refresh token, so the account keeps working after the access token expires.
/// Replaces an existing Codex account for the same ChatGPT account.
pub fn import_codex_from_cli(store: &GatewayStore) -> Result<String, OAuthError> {
    let home = std::path::PathBuf::from(std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default());
    let codex_home = std::env::var("CODEX_HOME").map(std::path::PathBuf::from).unwrap_or_else(|_| home.join(".codex"));
    let raw = std::fs::read_to_string(codex_home.join("auth.json"))
        .map_err(|_| OAuthError::LocalCredentials("No Codex CLI login found (~/.codex/auth.json); run `codex login` first.".into()))?;
    let auth: Value =
        serde_json::from_str(&raw).map_err(|_| OAuthError::LocalCredentials("~/.codex/auth.json is not valid JSON".into()))?;
    let t = &auth["tokens"];
    let access = t["access_token"]
        .as_str()
        .ok_or_else(|| OAuthError::LocalCredentials("The Codex CLI login has no access token; run `codex login` again.".into()))?;
    if t["refresh_token"].as_str().is_none() {
        return Err(OAuthError::LocalCredentials("The Codex CLI login has no refresh token; run `codex login` again.".into()));
    }
    let claims = t["id_token"].as_str().and_then(extract_jwt_claims).or_else(|| extract_jwt_claims(access)).unwrap_or(json!({}));
    let auth_claims = &claims["https://api.openai.com/auth"];
    let account_id = t["account_id"].as_str().or(auth_claims["chatgpt_account_id"].as_str());
    let email = claims["email"].as_str().map(String::from);
    let cred = json!({
        "access_token": access,
        "refresh_token": t["refresh_token"],
        "id_token": t["id_token"],
        "account_id": account_id,
        "plan": auth_claims["chatgpt_plan_type"].as_str().unwrap_or("free"),
        "email": email,
        "expires_at": extract_jwt_claims(access).and_then(|c| c["exp"].as_i64()).map(|s| s * 1000),
    });
    // Same ChatGPT account already connected (or one saved without a refresh token): update it.
    let existing = store.list_accounts().into_iter().find(|a| {
        a.provider == "codex"
            && (a.cred["account_id"].as_str().is_some_and(|id| Some(id) == account_id) || a.cred["refresh_token"].is_null())
    });
    store
        .update_or_save_account("codex", &cred, None, email.as_deref(), existing.as_ref().map(|a| a.id.as_str()))
        .map_err(OAuthError::Store)
}

/// Imports the token the Kiro IDE stored in ~/.aws/sso/cache.
pub fn import_kiro_from_ide(store: &GatewayStore) -> Result<String, OAuthError> {
    let home = std::path::PathBuf::from(std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default());
    let cache = home.join(".aws/sso/cache");
    let read = |p: &std::path::Path| std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let token = read(&cache.join("kiro-auth-token.json"))
        .or_else(|| {
            std::fs::read_dir(&cache)
                .ok()?
                .flatten()
                .filter_map(|e| read(&e.path()))
                .find(|v| v["refreshToken"].as_str().is_some_and(|t| t.starts_with("aorAAAAAG")))
        })
        .ok_or_else(|| OAuthError::LocalCredentials("No Kiro IDE login found in ~/.aws/sso/cache; sign in to Kiro first.".into()))?;
    let refresh = token["refreshToken"]
        .as_str()
        .ok_or_else(|| OAuthError::LocalCredentials("The Kiro IDE login has no refresh token; sign in to Kiro again.".into()))?;
    let mut cred = json!({
        "access_token": token["accessToken"],
        "refresh_token": refresh,
        "region": token["region"].as_str().unwrap_or(KIRO_REGION),
        "auth_method": token["authMethod"].as_str().unwrap_or("social"),
        "expires_at": token["expiresAt"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp_millis()),
    });
    // Builder ID logins keep their OIDC client next to the token, keyed by its hash.
    if let Some(hash) = token["clientIdHash"].as_str() {
        if let Some(c) = read(&cache.join(format!("{hash}.json"))) {
            cred["client_id"] = c["clientId"].clone();
            cred["client_secret"] = c["clientSecret"].clone();
        }
    }
    for dir in ["Library/Application Support/Kiro", ".config/Kiro", "AppData/Roaming/Kiro"] {
        if let Some(p) = read(&home.join(dir).join("User/globalStorage/kiro.kiroagent/profile.json")) {
            cred["profile_arn"] = p["arn"].clone();
            break;
        }
    }
    store.update_or_save_account("kiro", &cred, Some("Kiro IDE"), None, None).map_err(OAuthError::Store)
}
