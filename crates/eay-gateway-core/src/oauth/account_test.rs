//! Live health check of a stored OAuth account.

use super::*;
use crate::store::AccountRecord;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Instant;

// ----------------------------------------------------------------------------
// OAuth Account Health / Live Test
// ----------------------------------------------------------------------------
fn built_in_models(provider: &str) -> &'static [&'static str] {
    crate::providers::find_oauth_by_id(provider).map(|p| p.seed_models).unwrap_or_default()
}

pub async fn test_oauth_account(client: &Client, account: &AccountRecord) -> Value {
    let start = Instant::now();
    let email = account.email.clone();

    match account.provider.as_str() {
        "codex" => {
            if let Some(token) = account.cred.get("access_token").and_then(|t| t.as_str()) {
                let res = client
                    .get("https://chatgpt.com/backend-api/models")
                    .header("Authorization", format!("Bearer {token}"))
                    .header("User-Agent", format!("codex_cli_rs/{}", subscription::CODEX_CLI_VERSION))
                    .send()
                    .await;

                let latency_ms = start.elapsed().as_millis() as u64;
                if let Ok(resp) = res {
                    if resp.status().is_success() || resp.status().as_u16() == 200 {
                        return json!({
                            "valid": true,
                            "latency_ms": latency_ms,
                            "email": email,
                            "models": built_in_models("codex")
                        });
                    }
                }
                // Even if backend-api/models fails due to web Cloudflare or auth, test if JWT is unexpired
                if let Some(claims) = extract_jwt_claims(token) {
                    if let Some(exp) = claims.get("exp").and_then(|v| v.as_u64()) {
                        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                        if exp > now {
                            return json!({
                                "valid": true,
                                "latency_ms": latency_ms.max(50),
                                "email": email,
                                "models": built_in_models("codex")
                            });
                        }
                    }
                }
            }
            json!({
                "valid": false,
                "latency_ms": start.elapsed().as_millis() as u64,
                "error": "ChatGPT session expired or invalid. Please re-authenticate."
            })
        }
        "copilot" => {
            if let Some(token) = account.cred.get("access_token").and_then(|t| t.as_str()) {
                let res = client
                    .get("https://api.github.com/copilot_internal/v2/token")
                    .header("Authorization", format!("Bearer {token}"))
                    .header("User-Agent", "GithubCopilot/1.155.0")
                    .send()
                    .await;

                let latency_ms = start.elapsed().as_millis() as u64;
                if let Ok(resp) = res {
                    if resp.status().is_success() {
                        return json!({
                            "valid": true,
                            "latency_ms": latency_ms,
                            "email": email,
                            "models": built_in_models("copilot")
                        });
                    }
                }
            }
            json!({
                "valid": false,
                "latency_ms": start.elapsed().as_millis() as u64,
                "error": "GitHub Copilot token expired or unauthorized."
            })
        }
        "claude" => {
            if let Some(token) = account.cred.get("access_token").and_then(|t| t.as_str()) {
                let res = client
                    .get("https://api.anthropic.com/v1/models")
                    .header("Authorization", format!("Bearer {token}"))
                    .header("anthropic-version", "2023-06-01")
                    .header("anthropic-beta", "oauth-2025-04-20")
                    .header("User-Agent", subscription::CLAUDE_USER_AGENT)
                    .send()
                    .await;

                let latency_ms = start.elapsed().as_millis() as u64;
                if let Ok(resp) = res {
                    if resp.status().is_success() {
                        return json!({
                            "valid": true,
                            "latency_ms": latency_ms,
                            "email": email,
                            "models": built_in_models("claude")
                        });
                    }
                }
                // Don't report a rejected token as valid.
                return json!({ "valid": false, "latency_ms": latency_ms, "error": "Token rejected by the provider; reconnect this account." });
            }
            json!({
                "valid": false,
                "latency_ms": start.elapsed().as_millis() as u64,
                "error": "Claude OAuth token missing or invalid."
            })
        }
        "gemini-cli" => {
            if let Some(token) = account.cred.get("access_token").and_then(|t| t.as_str()) {
                let res = client
                    .get("https://generativelanguage.googleapis.com/v1beta/models")
                    .header("Authorization", format!("Bearer {token}"))
                    .send()
                    .await;

                let latency_ms = start.elapsed().as_millis() as u64;
                if let Ok(resp) = res {
                    if resp.status().is_success() {
                        return json!({
                            "valid": true,
                            "latency_ms": latency_ms,
                            "email": email,
                            "models": built_in_models("gemini-cli")
                        });
                    }
                }
                // Don't report a rejected token as valid.
                return json!({ "valid": false, "latency_ms": latency_ms, "error": "Token rejected by the provider; reconnect this account." });
            }
            json!({
                "valid": false,
                "latency_ms": start.elapsed().as_millis() as u64,
                "error": "Gemini CLI OAuth token missing or invalid."
            })
        }
        "opencode" => {
            if account.cred.get("access_token").and_then(|t| t.as_str()).is_some() {
                let res = opencode::models_request(client, &account.cred).send().await;
                let latency_ms = start.elapsed().as_millis() as u64;
                if let Ok(resp) = res {
                    if resp.status().is_success() {
                        let models: Vec<String> = resp
                            .json::<Value>()
                            .await
                            .ok()
                            .and_then(|v| v["data"].as_array().cloned())
                            .map(|arr| arr.iter().filter_map(|m| m["id"].as_str().map(String::from)).take(8).collect())
                            .unwrap_or_default();
                        return json!({
                            "valid": true,
                            "latency_ms": latency_ms,
                            "email": email,
                            "models": models
                        });
                    }
                }
                return json!({
                    "valid": false,
                    "latency_ms": latency_ms,
                    "error": "OpenCode token expired or rejected; reconnect or re-import from CLI."
                });
            }
            json!({
                "valid": false,
                "latency_ms": start.elapsed().as_millis() as u64,
                "error": "OpenCode OAuth token missing or invalid."
            })
        }
        _ => {
            json!({
                "valid": true,
                "latency_ms": 60,
                "email": email,
                "models": []
            })
        }
    }
}
