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

/// Imports the OpenCode CLI login from OpenCode v2's SQLite store (`~/.local/share/opencode/opencode.db`)
/// or OpenCode v1's legacy `~/.local/share/opencode/auth.json`.
pub fn import_opencode_from_cli(store: &GatewayStore) -> Result<String, OAuthError> {
    let home = std::path::PathBuf::from(std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default());
    let data_dir = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"))
        .join("opencode");

    let mut label: Option<String> = None;
    let mut parsed: Option<Value> = None;

    // 1. OpenCode v2.x SQLite (`opencode.db` -> `credential` table)
    let db_path = data_dir.join("opencode.db");
    if db_path.is_file() {
        if let Ok(conn) = rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT label, value FROM credential WHERE integration_id IN ('opencode', 'opencode-go') ORDER BY COALESCE(active, 0) DESC, time_updated DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            if let Some((lbl, raw)) = row {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if !lbl.trim().is_empty() {
                        label = Some(lbl);
                    }
                    parsed = Some(v);
                }
            }
        }
    }

    // 2. Fallback: OpenCode v1 legacy `auth.json`
    if parsed.is_none() {
        let auth_path = data_dir.join("auth.json");
        if let Ok(raw) = std::fs::read_to_string(&auth_path) {
            if let Ok(auth) = serde_json::from_str::<Value>(&raw) {
                parsed = auth.get("opencode").or_else(|| auth.get("opencode-go")).cloned();
            }
        }
    }

    let entry = parsed.ok_or_else(|| {
        OAuthError::LocalCredentials(
            "No OpenCode CLI login found (~/.local/share/opencode/opencode.db or auth.json); run `opencode auth login` first.".into(),
        )
    })?;

    let access = entry["access"]
        .as_str()
        .or_else(|| entry["access_token"].as_str())
        .or_else(|| entry["key"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OAuthError::LocalCredentials("The OpenCode CLI login has no access token or key; run `opencode auth login` again.".into())
        })?;

    let refresh = entry["refresh"].as_str().or_else(|| entry["refresh_token"].as_str());
    let expires_at = entry["expires"].as_i64().or_else(|| entry["expires_at"].as_i64()).map(|ts| {
        // Normalize seconds vs milliseconds
        if ts > 0 && ts < 10_000_000_000 {
            ts * 1000
        } else {
            ts
        }
    });
    let meta = &entry["metadata"];
    let claims = extract_jwt_claims(access).unwrap_or(json!({}));
    let email = meta["email"].as_str().or_else(|| claims["email"].as_str()).map(String::from);
    let account_id = meta["accountID"].as_str().or_else(|| claims["sub"].as_str()).map(String::from);
    let org_id = meta["orgID"].as_str().map(String::from);
    let org_name = meta["orgName"].as_str().map(String::from);
    let server = meta["server"].as_str().unwrap_or("https://opencode.ai/console");

    let cred = json!({
        "access_token": access,
        "refresh_token": refresh,
        "email": email,
        "account_id": account_id,
        "org_id": org_id,
        "org_name": org_name,
        "server": server,
        "expires_at": expires_at,
    });

    let effective_label = label.or(org_name).or_else(|| Some("OpenCode CLI".to_string()));
    let existing = store.list_accounts().into_iter().find(|a| {
        a.provider == "opencode"
            && ((account_id.is_some() && a.cred["account_id"].as_str() == account_id.as_deref())
                || (email.is_some() && a.email.as_deref() == email.as_deref()))
    });

    store
        .update_or_save_account("opencode", &cred, effective_label.as_deref(), email.as_deref(), existing.as_ref().map(|a| a.id.as_str()))
        .map_err(OAuthError::Store)
}
