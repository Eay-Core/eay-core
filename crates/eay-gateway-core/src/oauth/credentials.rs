//! Credential refresh for stored subscription accounts.

use super::error::OAuthError;

use super::claude::{CLAUDE_CLIENT_ID, CLAUDE_TOKEN_URL};
use super::codebuddy::{codebuddy, codebuddy_auth};
use super::device::{json_of, post_form_json, KIMI_CLIENT_ID, KIMI_TOKEN_URL, NOUS_AGENT_KEY_URL, NOUS_CLIENT_ID, NOUS_TOKEN_URL};
use super::grok::grok_device_headers;
use super::kiro::{kiro_oidc, KIRO_REGION, KIRO_SOCIAL_REFRESH_URL};
use super::minimax::{minimax_hosts, MINIMAX_CODE_CLIENT_ID};
use super::muse::mint_muse_key;
use super::tokens::now_ms;
use super::{
    iso_to_ms, kimi_headers, trae, zed, AG_CLIENT_ID, AG_CLIENT_SECRET, CLINE_API, GROK_CLIENT_ID, GROK_TOKEN_URL, OPENAI_CLIENT_ID,
};
use crate::store::{AccountRecord, GatewayStore};
use reqwest::Client;
use serde_json::{json, Value};

/// Refreshes the stored credential when it is about to expire (or `force`, after an upstream 401).
/// Returns the credential to use; persists it when it changed.
pub async fn fresh_credential(client: &Client, store: &GatewayStore, acc: &AccountRecord, force: bool) -> Result<Value, OAuthError> {
    let mut c = acc.cred.clone();
    let lead = 5 * 60_000;
    let expiring = |field: &str, c: &Value| c[field].as_f64().map(|e| (e as i64) - now_ms() < lead).unwrap_or(false);
    let refresh = c["refresh_token"].as_str().map(String::from);
    let changed = match acc.provider.as_str() {
        "copilot" => {
            // copilot_expires_at is in seconds
            let exp = c["copilot_expires_at"].as_f64().map(|s| (s * 1000.0) as i64).unwrap_or(0);
            if force || c["copilot_token"].as_str().is_none() || exp - now_ms() < lead {
                let gh = c["github_token"].as_str().or(c["access_token"].as_str()).unwrap_or("").to_string();
                let j: Value = client
                    .get("https://api.github.com/copilot_internal/v2/token")
                    .header("Authorization", format!("token {gh}"))
                    .header("Accept", "application/json")
                    .header("User-Agent", "GitHubCopilotChat/0.26.7")
                    .header("Editor-Version", "vscode/1.85.0")
                    .send()
                    .await
                    .map_err(OAuthError::transport("Copilot token"))?
                    .error_for_status()
                    .map_err(|e| OAuthError::provider("Copilot token", format!("{e} (no Copilot subscription?)")))?
                    .json()
                    .await
                    .map_err(OAuthError::transport("Copilot token"))?;
                c["copilot_token"] = j["token"].clone();
                c["copilot_expires_at"] = j["expires_at"].clone();
                true
            } else {
                false
            }
        }
        "muse" if force => {
            let meta = refresh.ok_or_else(|| OAuthError::provider("Muse Code", "login again"))?;
            c = mint_muse_key(client, &meta).await?;
            true
        }
        "zed" => zed::ensure_llm_token(client, &mut c, force, now_ms()).await?,
        "kilocode" | "muse" => false,
        p if force || expiring("expires_at", &c) || (p == "nous" && c["api_key"].is_null() && force) => {
            let Some(rt) = refresh else {
                if force {
                    return Err(OAuthError::expired(p, None));
                }
                return Ok(c);
            };
            let device_id = c["device_id"].as_str().unwrap_or("").to_string();
            let t = match p {
                "claude" => {
                    let res = client
                        .post(CLAUDE_TOKEN_URL)
                        .json(&json!({ "grant_type": "refresh_token", "refresh_token": rt, "client_id": CLAUDE_CLIENT_ID }))
                        .send()
                        .await
                        .map_err(OAuthError::transport("Claude refresh"))?;
                    if !res.status().is_success() {
                        return Err(OAuthError::provider("Claude", format!("refresh failed: {}", res.text().await.unwrap_or_default())));
                    }
                    res.json::<Value>().await.map_err(OAuthError::InvalidJson)?
                }
                "codex" => {
                    post_form_json(
                        client,
                        "https://auth.openai.com/oauth/token",
                        &[
                            ("grant_type", "refresh_token"),
                            ("refresh_token", &rt),
                            ("client_id", OPENAI_CLIENT_ID),
                            ("scope", "openid profile email offline_access"),
                        ],
                        &[],
                    )
                    .await?
                }
                "cline" => {
                    let r: Value = client
                        .post(format!("{CLINE_API}/auth/refresh"))
                        .json(&json!({ "refreshToken": rt, "grantType": "refresh_token", "clientType": "extension" }))
                        .send()
                        .await
                        .map_err(OAuthError::transport("Cline refresh"))?
                        .json()
                        .await
                        .map_err(OAuthError::transport("Cline refresh"))?;
                    let d = if r["data"].is_object() { &r["data"] } else { &r };
                    let Some(at) = d["accessToken"].as_str() else {
                        return Err(OAuthError::expired("Cline", None));
                    };
                    let exp_in = iso_to_ms(&d["expiresAt"]).map(|ms| (ms - now_ms()) / 1000);
                    json!({ "access_token": at, "refresh_token": d["refreshToken"], "expires_in": exp_in })
                }
                "codebuddy-cn" | "codebuddy-intl" => {
                    let cb = codebuddy(p);
                    let r = codebuddy_auth(client.post(format!("https://{}/v2/plugin/auth/token/refresh", cb.host)), &cb)
                        .header("Content-Type", "application/json")
                        .header("X-Refresh-Token", &rt)
                        .header("X-Auth-Refresh-Source", "plugin")
                        .body("{}");
                    let d = json_of(r, "CodeBuddy refresh").await?;
                    let Some(at) = d["data"]["accessToken"].as_str().filter(|_| d["code"] == 0) else {
                        return Err(OAuthError::expired("CodeBuddy", Some(d["msg"].as_str().unwrap_or("no token"))));
                    };
                    json!({ "access_token": at, "refresh_token": d["data"]["refreshToken"], "expires_in": d["data"]["expiresIn"] })
                }
                "trae" => {
                    let (at, rt, exp) = trae::exchange(client, &rt, None, now_ms()).await?;
                    json!({ "access_token": at, "refresh_token": rt, "expires_in": (exp - now_ms()) / 1000 })
                }
                "opencode" => super::opencode::refresh_opencode_token(client, &rt).await?,
                "minimax-code" | "minimax-code-global" => {
                    let (acct, _) = minimax_hosts(p);
                    post_form_json(
                        client,
                        &format!("{acct}/oauth2/token"),
                        &[
                            ("grant_type", "refresh_token"),
                            ("refresh_token", &rt),
                            ("client_id", MINIMAX_CODE_CLIENT_ID),
                            ("scope", "agent.default"),
                            ("audience", "agent-backend"),
                        ],
                        &[],
                    )
                    .await?
                }
                "kimi" => {
                    post_form_json(
                        client,
                        KIMI_TOKEN_URL,
                        &[("grant_type", "refresh_token"), ("refresh_token", &rt), ("client_id", KIMI_CLIENT_ID)],
                        &kimi_headers(&device_id),
                    )
                    .await?
                }
                "nous" => {
                    post_form_json(
                        client,
                        NOUS_TOKEN_URL,
                        &[("grant_type", "refresh_token"), ("refresh_token", &rt), ("client_id", NOUS_CLIENT_ID)],
                        &[],
                    )
                    .await?
                }
                "kiro" => {
                    let region = c["region"].as_str().unwrap_or(KIRO_REGION).to_string();
                    let req = match (c["client_id"].as_str(), c["client_secret"].as_str()) {
                        (Some(id), Some(sec)) => client.post(format!("{}/token", kiro_oidc(&region))).json(&json!({
                            "clientId": id, "clientSecret": sec, "refreshToken": rt, "grantType": "refresh_token",
                        })),
                        _ => {
                            client.post(KIRO_SOCIAL_REFRESH_URL).header("User-Agent", "kiro-cli/1.0.0").json(&json!({ "refreshToken": rt }))
                        }
                    };
                    let r: Value = req
                        .send()
                        .await
                        .map_err(OAuthError::transport("Kiro refresh"))?
                        .json()
                        .await
                        .map_err(OAuthError::transport("Kiro refresh"))?;
                    let Some(at) = r["accessToken"].as_str() else {
                        return Err(OAuthError::expired("Kiro", Some(r["message"].as_str().unwrap_or("no token"))));
                    };
                    if let Some(arn) = r["profileArn"].as_str() {
                        c["profile_arn"] = json!(arn);
                    }
                    json!({ "access_token": at, "refresh_token": r["refreshToken"], "expires_in": r["expiresIn"] })
                }
                "grok-cli" => {
                    post_form_json(
                        client,
                        GROK_TOKEN_URL,
                        &[("grant_type", "refresh_token"), ("refresh_token", &rt), ("client_id", GROK_CLIENT_ID)],
                        &grok_device_headers(),
                    )
                    .await?
                }
                "antigravity" => {
                    post_form_json(
                        client,
                        "https://oauth2.googleapis.com/token",
                        &[
                            ("grant_type", "refresh_token"),
                            ("refresh_token", &rt),
                            ("client_id", AG_CLIENT_ID),
                            ("client_secret", AG_CLIENT_SECRET),
                        ],
                        &[],
                    )
                    .await?
                }
                "gemini-cli" => {
                    let id = super::gemini::gemini_oauth_client_id(store).unwrap_or_default();
                    let sec = super::gemini::gemini_oauth_client_secret(store);
                    post_form_json(
                        client,
                        "https://oauth2.googleapis.com/token",
                        &[("grant_type", "refresh_token"), ("refresh_token", &rt), ("client_id", &id), ("client_secret", &sec)],
                        &[],
                    )
                    .await?
                }
                _ => return Ok(c),
            };
            if let Some(e) = t.get("error") {
                return Err(OAuthError::provider(
                    p,
                    format!("refresh failed: {}", t["error_description"].as_str().or(e.as_str()).unwrap_or("error")),
                ));
            }
            c["access_token"] = t["access_token"].clone();
            if let Some(r) = t["refresh_token"].as_str() {
                c["refresh_token"] = json!(r);
            }
            if let Some(s) = t["expires_in"].as_i64() {
                c["expires_at"] = json!(now_ms() + s * 1000);
            }
            if p == "nous" {
                if let Some(o) = c.as_object_mut() {
                    o.remove("api_key");
                }
                if let Ok(r) = client
                    .post(NOUS_AGENT_KEY_URL)
                    .bearer_auth(c["access_token"].as_str().unwrap_or(""))
                    .json(&json!({ "min_ttl_seconds": 7200 }))
                    .send()
                    .await
                {
                    if let Ok(j) = r.json::<Value>().await {
                        if let Some(k) = j["api_key"].as_str() {
                            c["api_key"] = json!(k);
                        }
                    }
                }
            }
            true
        }
        _ => false,
    };
    // With every new token, so an upgrade or an ended subscription shows within the hour.
    if acc.provider == "antigravity" && changed {
        let account = super::antigravity::ag_load(client, c["access_token"].as_str().unwrap_or("")).await;
        if let Some(plan) = account.as_ref().and_then(super::antigravity::ag_plan) {
            c["plan"] = json!(plan);
        }
    }
    if acc.provider == "claude" && changed {
        if let Some(plan) = super::claude::claude_plan(client, c["access_token"].as_str().unwrap_or("")).await {
            c["plan"] = json!(plan);
        }
    }
    // Gemini routes through Cloud Code Assist, which needs the account's project id.
    let mut changed = changed;
    if acc.provider == "gemini-cli" && c["project_id"].as_str().is_none() {
        let tok = c["access_token"].as_str().unwrap_or("").to_string();
        if let Ok(r) = client
            .post("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist")
            .bearer_auth(&tok)
            .json(&json!({ "metadata": { "ideType": 9, "platform": 3, "pluginType": 2 }, "mode": 1 }))
            .send()
            .await
        {
            if let Ok(d) = r.json::<Value>().await {
                let proj = d["cloudaicompanionProject"]["id"].as_str().or(d["cloudaicompanionProject"].as_str()).map(String::from);
                if let Some(pid) = proj {
                    c["project_id"] = json!(pid);
                    changed = true;
                }
            }
        }
    }
    if changed {
        store.update_or_save_account(&acc.provider, &c, None, None, Some(&acc.id)).map_err(OAuthError::Store)?;
    }
    Ok(c)
}
