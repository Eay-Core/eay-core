use super::error::OAuthError;
use crate::oauth::html::parse_callback_code_or_token;
use crate::oauth::{now_ms, post_form_json, spawn_callback_listener, urlencoding_encode, OAuthManager, OAuthSession};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const AG_CLIENT_ID: &str = "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
pub const AG_CLIENT_SECRET: &str = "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";
const AG_REDIRECT_PORT: u16 = 54547;
pub const AG_USER_AGENT: &str = "antigravity/hub/2.24.0 darwin/arm64";
pub const AG_CHAT_BASE: &str = "https://daily-cloudcode-pa.googleapis.com";
/// Fallback thought signature the API accepts for the first function call of a turn.
pub const AG_DEFAULT_THOUGHT_SIGNATURE: &str = include_str!("antigravity_sig.txt");

fn ag_platform() -> u8 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => 2,
        ("macos", _) => 1,
        ("linux", "aarch64") => 4,
        ("linux", _) => 3,
        _ => 5,
    }
}

pub async fn start_antigravity_flow(client: &Client, mgr: &OAuthManager, store: &GatewayStore, account_id: Option<String>) -> Value {
    let session_id = Uuid::new_v4().to_string();
    let redirect = format!("http://localhost:{AG_REDIRECT_PORT}/callback");
    let scopes = ["cloud-platform", "userinfo.email", "userinfo.profile", "cclog", "experimentsandconfigs"]
        .map(|s| format!("https://www.googleapis.com/auth/{s}"))
        .join(" ");
    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}&access_type=offline&prompt=select_account%20consent",
        urlencoding_encode(AG_CLIENT_ID), urlencoding_encode(&redirect), urlencoding_encode(&scopes), session_id
    );
    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "antigravity".into(),
        account_id: account_id.clone(),
        kind: "redirect".into(),
        code_verifier: None,
        device_code: None,
        device_id: None,
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });
    spawn_callback_listener(
        AG_REDIRECT_PORT,
        session_id.clone(),
        "antigravity".into(),
        client.clone(),
        mgr.clone(),
        store.clone(),
        account_id,
    );
    json!({ "kind": "redirect", "session_id": session_id, "auth_url": auth_url, "redirect_uri": redirect, "auto_callback": true })
}

fn ag_metadata() -> Value {
    json!({ "ideType": 9, "platform": ag_platform(), "pluginType": 2 })
}

/// The account's Cloud Code project and plan.
pub(super) async fn ag_load(client: &Client, token: &str) -> Option<Value> {
    client
        .post("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist")
        .bearer_auth(token)
        .header("User-Agent", AG_USER_AGENT)
        .header("x-request-source", "local")
        .json(&json!({ "metadata": ag_metadata() }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()
}

/// `g1-pro-tier` is "pro". `currentTier` stays `free-tier` for paying accounts, so only `paidTier` counts.
/// None for an error answer, or an account that has no tier yet.
pub(super) fn ag_plan(d: &Value) -> Option<String> {
    d["currentTier"].as_object()?;
    let id = d["paidTier"]["id"].as_str().unwrap_or("free-tier");
    Some(id.trim_start_matches("g1-").trim_end_matches("-tier").to_string())
}

/// Finds (or onboards) the Cloud Code project the account chats through.
async fn ag_project(client: &Client, token: &str, d: &Value) -> Option<String> {
    let pick = |d: &Value| d["cloudaicompanionProject"]["id"].as_str().or(d["cloudaicompanionProject"].as_str()).map(String::from);
    if let Some(p) = pick(d) {
        return Some(p);
    }
    let tier = d["allowedTiers"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["isDefault"] == true))
        .and_then(|t| t["id"].as_str())
        .unwrap_or("legacy-tier")
        .to_string();
    for _ in 0..10 {
        let r: Value = client
            .post("https://cloudcode-pa.googleapis.com/v1internal:onboardUser")
            .bearer_auth(token)
            .header("User-Agent", AG_USER_AGENT)
            .json(&json!({ "tierId": tier, "metadata": ag_metadata() }))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        if r["done"] == true {
            return r["response"]["cloudaicompanionProject"]["id"].as_str().map(String::from);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    None
}

pub async fn complete_antigravity_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    code: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    let redirect = format!("http://localhost:{AG_REDIRECT_PORT}/callback");
    let code = parse_callback_code_or_token(code);
    let t = post_form_json(
        client,
        "https://oauth2.googleapis.com/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", AG_CLIENT_ID),
            ("client_secret", AG_CLIENT_SECRET),
            ("code", &code),
            ("redirect_uri", &redirect),
        ],
        &[],
    )
    .await?;
    let Some(access) = t["access_token"].as_str() else {
        return Err(OAuthError::provider(
            "Antigravity",
            format!("login failed: {}", t["error_description"].as_str().or(t["error"].as_str()).unwrap_or("no access token")),
        ));
    };
    let email = match client.get("https://www.googleapis.com/oauth2/v1/userinfo?alt=json").bearer_auth(access).send().await {
        Ok(r) => r.json::<Value>().await.ok().and_then(|u| u["email"].as_str().map(String::from)),
        Err(_) => None,
    };
    let (project_id, plan) = match ag_load(client, access).await {
        Some(d) => (ag_project(client, access, &d).await, ag_plan(&d)),
        None => (None, None),
    };
    let cred = json!({
        "access_token": access, "refresh_token": t["refresh_token"],
        "expires_at": t["expires_in"].as_i64().map(|s| now_ms() + s * 1000),
        "project_id": project_id, "plan": plan, "email": email,
    });
    store.update_or_save_account("antigravity", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;
    mgr.remove_session(session_id);
    Ok(())
}

/// The model name Antigravity's chat endpoint expects. Since the Gemini 4 release it takes the ids
/// `fetchAvailableModels` lists, unchanged (`gemini-4-hydrogen-medium`); a `(level)` suffix is a 404.
/// Only names that were renamed upstream are mapped.
pub fn ag_upstream_model(model: &str) -> String {
    match model {
        // 3.8 Flash is now one tiered model; the level comes from the thinking config.
        m if m == "gemini-3.8-flash" || m.starts_with("gemini-3.8-flash-") => "gemini-3.8-flash-tiered".into(),
        "gemini-4-carbon" | "gemini-4-hydrogen" | "gemini-4-neon" | "gemini-helium" | "claude-sonnet-5-5" | "claude-opus-5-5" => {
            format!("{model}-medium")
        }
        _ => model.into(),
    }
}
