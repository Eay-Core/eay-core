//! Trae (ByteDance) SOLO agent. Login is a browser redirect that hands back a refresh token;
//! chat creates a remote agent session, then streams that session's events.
//! Text only: the whole conversation is flattened into one query, and tools are not forwarded.
use super::error::OAuthError;

use super::{spawn_callback_listener, urlencoding_decode, urlencoding_encode, OAuthManager, OAuthSession};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

const CLIENT_ID: &str = "ono9krqynydwx5";
const PORT: u16 = 54549;
/// Trae's APIs answer on several origins depending on region; try each.
const API_ORIGINS: &[&str] = &["https://api.marscode.com", "https://api.trae.ai", "https://www.trae.ai", "https://www.marscode.com"];
const CHAT_BASE: &str = "https://core-normal.trae.ai/api/remote/v1";
/// shortcut: pinned client identity; bump it if Trae starts rejecting old clients.
const APP_VERSION: &str = "3.5.54";
const AUTH_UA: &str = "Trae/1.0.0";
const CHAT_UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

/// First string at any of these JSON paths (Trae's casing varies by endpoint).
fn pick(v: &Value, paths: &[&[&str]]) -> Option<String> {
    paths.iter().find_map(|path| {
        let mut cur = v;
        for k in *path {
            cur = cur.get(*k)?;
        }
        cur.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from).or_else(|| cur.as_i64().map(|i| i.to_string()))
    })
}

async fn post_first(client: &Client, path: &str, body: &Value, token: Option<&str>, want: &[&[&str]]) -> Result<Value, OAuthError> {
    let mut last = String::from("no response");
    for origin in API_ORIGINS {
        let mut r = client.post(format!("{origin}{path}")).header("Accept", "application/json").header("User-Agent", AUTH_UA).json(body);
        if let Some(t) = token {
            r = r.header("x-cloudide-token", t);
        }
        match r.send().await {
            Ok(res) if res.status().is_success() => match res.json::<Value>().await {
                Ok(v) if pick(&v, want).is_some() => return Ok(v),
                Ok(v) => {
                    last = format!(
                        "{origin}: {}",
                        pick(&v, &[&["message"], &["msg"], &["Result", "Message"]]).unwrap_or_else(|| "unexpected answer".into())
                    )
                }
                Err(e) => last = format!("{origin}: {e}"),
            },
            Ok(res) => last = format!("{origin}: HTTP {}", res.status()),
            Err(e) => last = format!("{origin}: {e}"),
        }
    }
    Err(OAuthError::provider("Trae", last.to_string()))
}

pub async fn start_trae_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    account_id: Option<String>,
) -> Result<Value, OAuthError> {
    let trace = Uuid::new_v4().to_string();
    let body = json!({ "loginTraceID": trace, "login_trace_id": trace });
    let host_paths: &[&[&str]] = &[
        &["Result", "LoginHost"],
        &["Result", "loginHost"],
        &["Result", "LoginURL"],
        &["data", "loginHost"],
        &["LoginHost"],
        &["loginHost"],
    ];
    let mut host = None;
    for origin in API_ORIGINS.iter().take(3) {
        let r =
            client.post(format!("{origin}/cloudide/api/v3/trae/GetLoginGuidance")).header("User-Agent", AUTH_UA).json(&body).send().await;
        if let Ok(v) = match r {
            Ok(res) if res.status().is_success() => res.json::<Value>().await.map_err(|e| e.to_string()),
            _ => Err(String::new()),
        } {
            host = pick(&v, host_paths);
            if host.is_some() {
                break;
            }
        }
    }
    let host = host.ok_or_else(|| OAuthError::provider("Trae", "could not get a login host"))?;
    let host = if host.starts_with("http") { host } else { format!("https://{}", host.trim_start_matches('/')) };
    let callback = format!("http://127.0.0.1:{PORT}/callback");
    let machine = Uuid::new_v4().to_string();
    let q = [
        ("login_version", "1"),
        ("auth_from", "trae"),
        ("login_channel", "native_ide"),
        ("plugin_version", "local"),
        ("auth_type", "local"),
        ("client_id", CLIENT_ID),
        ("redirect", "0"),
        ("login_trace_id", &trace),
        ("auth_callback_url", &callback),
        ("machine_id", &machine),
        ("device_id", "0"),
        ("x_device_id", "0"),
        ("x_machine_id", &machine),
        ("x_device_brand", "unknown"),
        ("x_device_type", "unknown"),
        ("x_os_version", "unknown"),
        ("x_env", ""),
        ("x_app_version", APP_VERSION),
        ("x_app_type", "stable"),
    ];
    let qs: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", urlencoding_encode(v))).collect();
    let auth_url = format!("{}/authorization?{}", host.trim_end_matches('/'), qs.join("&"));
    let session_id = Uuid::new_v4().to_string();
    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "trae".into(),
        account_id: account_id.clone(),
        kind: "redirect".into(),
        code_verifier: None,
        device_code: None,
        device_id: None,
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });
    spawn_callback_listener(PORT, session_id.clone(), "trae".into(), client.clone(), mgr.clone(), store.clone(), account_id);
    Ok(json!({ "kind": "redirect", "session_id": session_id, "auth_url": auth_url, "redirect_uri": callback, "auto_callback": true }))
}

/// `ExpiresAt` is epoch seconds (or ms); returns epoch ms.
fn expires_ms(v: &Value, now_ms: i64) -> i64 {
    match pick(v, &[&["Result", "ExpiresAt"], &["Result", "expiresAt"], &["result", "expires_at"], &["expiresAt"]])
        .and_then(|s| s.parse::<i64>().ok())
    {
        Some(t) if t > 1_000_000_000_000 => t,
        Some(t) if t > 0 => t * 1000,
        _ => now_ms + 14 * 86_400_000,
    }
}

/// Refresh token → access token. Returns (access, refresh, expires_at_ms).
pub async fn exchange(client: &Client, refresh: &str, cloudide: Option<&str>, now_ms: i64) -> Result<(String, String, i64), OAuthError> {
    let body = json!({ "ClientID": CLIENT_ID, "RefreshToken": refresh, "ClientSecret": "-", "UserID": "" });
    let at_paths: &[&[&str]] = &[&["Result", "AccessToken"], &["Result", "accessToken"], &["result", "access_token"], &["accessToken"]];
    let v = post_first(client, "/cloudide/api/v3/trae/oauth/ExchangeToken", &body, cloudide, at_paths).await?;
    let at = pick(&v, at_paths).unwrap_or_default();
    let rt =
        pick(&v, &[&["Result", "RefreshToken"], &["result", "refresh_token"], &["refreshToken"]]).unwrap_or_else(|| refresh.to_string());
    Ok((at, rt, expires_ms(&v, now_ms)))
}

pub async fn complete_trae_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    query: &str,
    target_account_id: Option<&str>,
    now_ms: i64,
) -> Result<(), OAuthError> {
    let field = |names: &[&str]| {
        query
            .split('&')
            .find_map(|p| p.split_once('=').filter(|(k, _)| names.contains(k)).map(|(_, v)| urlencoding_decode(v)))
            .filter(|v| !v.is_empty())
    };
    if let Some(e) = field(&["error", "error_code", "errorCode"]) {
        return Err(OAuthError::provider("Trae", format!("login failed: {e}")));
    }
    let trimmed = query.trim();
    let looks_like_callback = (trimmed.contains('?') || trimmed.contains('=') || trimmed.contains('&'))
        && (trimmed.contains("refreshToken") || trimmed.contains("refresh_token") || trimmed.contains("RefreshToken"));
    let (at, rt, exp) = if looks_like_callback {
        let refresh = field(&["refreshToken", "refresh_token", "RefreshToken"])
            .ok_or_else(|| OAuthError::provider("Trae", "callback has no refresh token"))?;
        let cloudide = field(&["x-cloudide-token", "xCloudideToken", "accessToken", "access_token", "token"]);
        exchange(client, &refresh, cloudide.as_deref(), now_ms).await?
    } else {
        // Paste-token fallback: allow pasting a raw Cloud-IDE-JWT or Bearer token directly
        let clean = trimmed
            .strip_prefix("Cloud-IDE-JWT ")
            .or_else(|| trimmed.strip_prefix("Bearer "))
            .or_else(|| trimmed.strip_prefix("bearer "))
            .unwrap_or(trimmed)
            .trim();
        if clean.is_empty() {
            return Err(OAuthError::provider("Trae", "callback has no refresh token or Cloud-IDE-JWT"));
        }
        (clean.to_string(), String::new(), now_ms + 14 * 86_400_000)
    };
    let info = post_first(client, "/cloudide/api/v3/trae/GetUserInfo", &json!({}), Some(&at), &[&["Result"]]).await.unwrap_or(json!({}));
    let ai_region = pick(&info, &[&["Result", "AIRegion"], &["Result", "aiRegion"]]).unwrap_or_else(|| "US-East".into());
    let r = ai_region.to_lowercase();
    let scope = if r == "sg" || r.contains("singapore") {
        "marscode-sg"
    } else if r.contains("cn") || r.contains("china") {
        "marscode-cn"
    } else {
        "marscode-us"
    };
    let email = pick(&info, &[&["Result", "NonPlainTextEmail"], &["Result", "Email"], &["Result", "ScreenName"], &["Result", "Nickname"]]);
    let cred = json!({
        "access_token": at, "refresh_token": rt, "expires_at": exp, "email": email,
        "ai_region": ai_region, "region": pick(&info, &[&["Result", "Region"]]).unwrap_or_else(|| ai_region.clone()),
        "tenant": pick(&info, &[&["Result", "TenantID"]]).unwrap_or_else(|| "marscode".into()),
        "user_region": if ai_region.eq_ignore_ascii_case("sg") { "SG" } else { "US" }, "scope": scope,
    });
    store.update_or_save_account("trae", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;
    mgr.remove_session(session_id);
    Ok(())
}

fn headers(r: reqwest::RequestBuilder, cred: &Value) -> reqwest::RequestBuilder {
    r.header("Authorization", format!("Cloud-IDE-JWT {}", cred["access_token"].as_str().unwrap_or("")))
        .header("X-Trae-Client-Type", "web")
        .header("X-Preferenced-Language", "en")
        .header("x-user-region", cred["user_region"].as_str().unwrap_or("US"))
        .header("Referer", "https://solo.trae.ai/")
        .header("User-Agent", CHAT_UA)
}

fn flatten(body: &Value) -> String {
    let parts: Vec<String> = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let text = match &m["content"] {
                Value::String(s) => s.clone(),
                Value::Array(a) => a.iter().filter_map(|p| p["text"].as_str().or(p.as_str())).collect::<Vec<_>>().join(""),
                _ => String::new(),
            };
            match m["role"].as_str() {
                Some("system") => format!("[System]\n{text}"),
                Some("assistant") => format!("[Assistant]\n{text}"),
                _ => text,
            }
        })
        .collect();
    json!([{ "type": "text", "data": { "content": parts.join("\n\n") } }]).to_string()
}

/// Step 1: create the agent session. The engine sends it, then calls [`open_events`].
pub fn chat_request(client: &Client, cred: &Value, model: &str, body: &Value) -> (reqwest::RequestBuilder, &'static str) {
    let m = model.trim().to_lowercase();
    let (mode, strategy, name) = match m.as_str() {
        "work" | "auto-work" | "solo-work" => ("work", "auto", ""),
        "" | "auto" => ("code", "auto", ""),
        _ => ("code", "manual", model),
    };
    let common = json!({
        "language": "en-us", "app_language": "en", "quality": "stable", "app_version": "1.0.0.1229", "web_id": "",
        "user_identity": "Free", "is_freshman": "0", "biz_user_id": "", "user_unique_id": "",
        "scope": cred["scope"].as_str().unwrap_or("marscode-us"), "tenant": cred["tenant"].as_str().unwrap_or("marscode"),
        "region": cred["region"].as_str().unwrap_or("US-East"), "aiRegion": cred["ai_region"].as_str().unwrap_or("US-East"),
        "is_privacy_mode": 0, "privacy_mode": "off", "solo_chat_mode": mode,
    });
    let payload = json!({
        "mode": mode, "environment_id": "default", "env": "remote", "auto_create_project": false, "origin": "web",
        "initial_message": {
            "chat_session_id": "", "content": [], "query": flatten(body), "model_name": name,
            "agent_type": "solo_agent_remote", "model_selection_strategy": strategy, "common_params": common.to_string(),
        },
    });
    (headers(client.post(format!("{CHAT_BASE}/chat_sessions")), cred).header("Accept", "application/json").json(&payload), "trae")
}

/// Step 2: read the new session's ids and open its event stream.
pub async fn open_events(client: &Client, cred: &Value, created: reqwest::Response) -> Result<reqwest::Response, OAuthError> {
    let v: Value = created.json().await.map_err(OAuthError::transport("Trae"))?;
    let (Some(sid), Some(mid)) = (v["data"]["chat_session_id"].as_str(), v["data"]["message_id"].as_str()) else {
        let why = v["message"].as_str().or(v["msg"].as_str()).map(String::from).unwrap_or_else(|| v.to_string());
        return Err(OAuthError::provider("Trae", format!("could not start a session: {why}")));
    };
    headers(client.get(format!("{CHAT_BASE}/chat_sessions/{sid}/events")), cred)
        .query(&[("reply_to_message_id", mid)])
        .header("Accept", "text/event-stream")
        .send()
        .await
        .map_err(OAuthError::transport("Trae"))
}

/// Events stream `plan_item` frames whose `thought` is the cumulative text of that item, so
/// only the newly added suffix is emitted. Returns the text to send, if any.
#[derive(Default)]
pub struct PlanText {
    order: Vec<String>,
    text: std::collections::HashMap<String, String>,
    sent: usize,
}

impl PlanText {
    pub fn push(&mut self, ev: &Value) -> Option<String> {
        let id = ev["id"].as_str()?.to_string();
        let t = ev["thought"].as_str().unwrap_or("");
        if !self.text.contains_key(&id) {
            self.order.push(id.clone());
        }
        let cur = self.text.entry(id).or_default();
        if t.len() >= cur.len() {
            *cur = t.to_string();
        }
        let full: String = self.order.iter().map(|i| self.text[i].as_str()).collect();
        let piece = full.get(self.sent..).unwrap_or("").to_string();
        self.sent = full.len();
        (!piece.is_empty()).then_some(piece)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_items_emit_only_new_text_across_items() {
        let mut p = PlanText::default();
        assert_eq!(p.push(&json!({"id":"a","thought":"Hel"})).as_deref(), Some("Hel"));
        assert_eq!(p.push(&json!({"id":"a","thought":"Hello"})).as_deref(), Some("lo"));
        assert_eq!(p.push(&json!({"id":"a","thought":"Hello"})), None);
        assert_eq!(p.push(&json!({"id":"b","thought":" world"})).as_deref(), Some(" world"));
    }

    #[test]
    fn flattens_roles_and_picks_mode() {
        let body = json!({"messages":[{"role":"system","content":"S"},{"role":"user","content":[{"type":"text","text":"Q"}]}]});
        let q: Value = serde_json::from_str(&flatten(&body)).unwrap();
        assert_eq!(q[0]["data"]["content"], "[System]\nS\n\nQ");
        let (r, kind) = chat_request(&Client::new(), &json!({"access_token":"t"}), "gpt-5.4", &body);
        assert_eq!(kind, "trae");
        let r = r.build().unwrap();
        assert_eq!(r.headers()["authorization"], "Cloud-IDE-JWT t");
        let b: Value = serde_json::from_slice(r.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(b["initial_message"]["model_selection_strategy"], "manual");
        assert_eq!(b["initial_message"]["model_name"], "gpt-5.4");
    }

    #[test]
    fn reads_trae_expiry_in_seconds_or_ms() {
        assert_eq!(expires_ms(&json!({"Result":{"ExpiresAt":2_000_000_000}}), 0), 2_000_000_000_000);
        assert_eq!(expires_ms(&json!({"Result":{"ExpiresAt":2_000_000_000_000_i64}}), 0), 2_000_000_000_000);
        assert_eq!(expires_ms(&json!({}), 5), 5 + 14 * 86_400_000);
    }
}
