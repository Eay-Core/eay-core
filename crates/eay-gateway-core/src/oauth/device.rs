//! Generic RFC 8628 device login (Kimi, Muse, Nous, Kilo Code, Grok CLI) plus the Kiro, CodeBuddy, Z.ai and MiniMax variants.

use super::error::OAuthError;

use super::codebuddy::{codebuddy, codebuddy_auth};
use super::grok::{grok_device_headers, GROK_CLIENT_ID, GROK_DEVICE_URL, GROK_SCOPE, GROK_TOKEN_URL};
use super::kiro::{kiro_oidc, kiro_register_client, KIRO_REGION, KIRO_START_URL};
use super::manager::{OAuthManager, OAuthSession};
use super::minimax::{minimax_hosts, MINIMAX_CODE_CLIENT_ID};
use super::muse::{mint_muse_key, MUSE_CLIENT_ID, MUSE_DEVICE_URL, MUSE_TOKEN_URL};
use super::tokens::{extract_jwt_claims, generate_pkce_challenge, generate_pkce_verifier, now_ms};
use super::zai::{zai_data, zai_plan_key, ZCODE_INIT_URL, ZCODE_POLL_URL};
use super::{grok_headers, urlencoding_encode, GROK_API};
use crate::store::GatewayStore;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const KIMI_CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
pub(super) const KIMI_DEVICE_URL: &str = "https://auth.kimi.com/api/oauth/device_authorization";
pub(super) const KIMI_TOKEN_URL: &str = "https://auth.kimi.com/api/oauth/token";
pub(super) const NOUS_CLIENT_ID: &str = "hermes-cli";
pub(super) const NOUS_DEVICE_URL: &str = "https://portal.nousresearch.com/api/oauth/device/code";
pub(super) const NOUS_TOKEN_URL: &str = "https://portal.nousresearch.com/api/oauth/token";
pub(super) const NOUS_AGENT_KEY_URL: &str = "https://portal.nousresearch.com/api/oauth/agent-key";
pub(super) const NOUS_SCOPE: &str = "inference:invoke inference:mint_agent_key";
pub(super) const KILO_CODES_URL: &str = "https://api.kilo.ai/api/device-auth/codes";
pub(super) const KILO_PROFILE_URL: &str = "https://api.kilo.ai/api/profile";

pub(super) async fn json_of(r: reqwest::RequestBuilder, who: &str) -> Result<Value, OAuthError> {
    let res = r.send().await.map_err(OAuthError::transport(who))?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(OAuthError::UpstreamStatus {
            who: who.to_string(),
            status: status.as_u16(),
            detail: Some(text.chars().take(200).collect()),
        });
    }
    serde_json::from_str(&text).map_err(|e| OAuthError::provider(who, format!("invalid JSON response: {e}")))
}

pub fn kimi_headers(device_id: &str) -> Vec<(&'static str, String)> {
    vec![
        ("X-Msh-Platform", "beacon".into()),
        ("X-Msh-Version", "1.0.0".into()),
        ("X-Msh-Device-Name", "unknown".into()),
        ("X-Msh-Device-Model", format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)),
        ("X-Msh-Device-Id", device_id.to_string()),
    ]
}

/// Endpoints and extras for a standard RFC 8628 device login.
pub(super) struct DeviceCfg {
    client_id: &'static str,
    device_url: &'static str,
    token_url: &'static str,
    pub(super) scope: Option<&'static str>,
    headers: Vec<(&'static str, String)>,
}

pub(super) fn device_cfg(provider: &str, device_id: &str) -> Option<DeviceCfg> {
    let cfg = |client_id, device_url, token_url, scope, headers| DeviceCfg { client_id, device_url, token_url, scope, headers };
    match provider {
        "kimi" => Some(cfg(KIMI_CLIENT_ID, KIMI_DEVICE_URL, KIMI_TOKEN_URL, None, kimi_headers(device_id))),
        "muse" => Some(cfg(MUSE_CLIENT_ID, MUSE_DEVICE_URL, MUSE_TOKEN_URL, None, vec![("x-api-version", "1.0.0".into())])),
        "nous" => Some(cfg(NOUS_CLIENT_ID, NOUS_DEVICE_URL, NOUS_TOKEN_URL, Some(NOUS_SCOPE), vec![])),
        "grok-cli" => Some(cfg(GROK_CLIENT_ID, GROK_DEVICE_URL, GROK_TOKEN_URL, Some(GROK_SCOPE), grok_device_headers())),
        _ => None,
    }
}

pub(super) async fn post_form_json(
    client: &Client,
    url: &str,
    form: &[(&str, &str)],
    headers: &[(&'static str, String)],
) -> Result<Value, OAuthError> {
    let mut req = client.post(url).header("Accept", "application/json").form(form);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let res = req.send().await.map_err(OAuthError::transport(url))?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or(json!({}));
    // Device-flow token endpoints answer pending states with 4xx + error field; let callers classify.
    if !status.is_success() && body.get("error").is_none() {
        return Err(OAuthError::UpstreamStatus { who: url.to_string(), status: status.as_u16(), detail: None });
    }
    Ok(body)
}

pub async fn start_device_flow(
    client: &Client,
    mgr: &OAuthManager,
    provider: &str,
    account_id: Option<String>,
) -> Result<Value, OAuthError> {
    let session_id = Uuid::new_v4().to_string();
    let device_id = Uuid::new_v4().to_string();

    let mut code_verifier = None;
    let (device_code, user_code, verification_uri, interval, expires_in) = if provider == "kiro" {
        let (cid, csec) = kiro_register_client(client, KIRO_REGION).await?;
        let d: Value = client
            .post(format!("{}/device_authorization", kiro_oidc(KIRO_REGION)))
            .json(&json!({ "clientId": cid, "clientSecret": csec, "startUrl": KIRO_START_URL }))
            .send()
            .await
            .map_err(OAuthError::transport("Kiro"))?
            .json()
            .await
            .map_err(OAuthError::transport("Kiro"))?;
        let Some(dc) = d["deviceCode"].as_str() else {
            return Err(OAuthError::provider(
                "Kiro",
                format!("device login failed: {}", d["message"].as_str().unwrap_or("no device code")),
            ));
        };
        // The OIDC client is needed again to poll and to refresh; carry it in the verifier slot.
        code_verifier = Some(json!({ "client_id": cid, "client_secret": csec }).to_string());
        (
            dc.to_string(),
            d["userCode"].as_str().unwrap_or("").to_string(),
            d["verificationUriComplete"].as_str().or(d["verificationUri"].as_str()).unwrap_or("").to_string(),
            d["interval"].as_u64().unwrap_or(5),
            d["expiresIn"].as_u64().unwrap_or(600),
        )
    } else if provider.starts_with("minimax-code") {
        let verifier = generate_pkce_verifier();
        let challenge = generate_pkce_challenge(&verifier);
        let (acct, _) = minimax_hosts(provider);
        let d = post_form_json(
            client,
            &format!("{acct}/oauth2/device/code"),
            &[
                ("client_id", MINIMAX_CODE_CLIENT_ID),
                ("scope", "agent.default"),
                ("audience", "agent-backend"),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
            &[],
        )
        .await?;
        if let Some(err) = d["error"].as_str() {
            return Err(OAuthError::provider("MiniMax Code", d["error_description"].as_str().unwrap_or(err).to_string()));
        }
        code_verifier = Some(verifier);
        let user_code = d["user_code"].as_str().unwrap_or("").to_string();
        // MiniMax may omit device_code and poll by user_code instead.
        let dc = d["device_code"].as_str().unwrap_or(&user_code).to_string();
        let uri = d["verification_uri_complete"]
            .as_str()
            .or(d["verification_uri"].as_str())
            .or(d["verification_url"].as_str())
            .unwrap_or("")
            .to_string();
        let raw_interval = d["interval"].as_u64().unwrap_or(5);
        let interval = if raw_interval >= 60 { (raw_interval / 1000).max(2) } else { raw_interval.max(2) };
        // expires_in may be seconds, ms, or an epoch; clamp to something sane.
        let exp = d["expires_in"].as_u64().or(d["expired_in"].as_u64()).unwrap_or(900);
        let exp = if exp > 86_400 { 900 } else { exp };
        (dc, user_code, uri, interval, exp)
    } else if provider.starts_with("codebuddy") {
        let cb = codebuddy(provider);
        let r = codebuddy_auth(client.post(format!("https://{}/v2/plugin/auth/state", cb.host)), &cb)
            .query(&[("platform", cb.platform)])
            .header("Content-Type", "application/json")
            .header("X-No-Authorization", "true")
            .header("X-No-User-Id", "true")
            .body("{}");
        let d = json_of(r, "CodeBuddy").await?;
        let (Some(state), Some(url)) = (d["data"]["state"].as_str(), d["data"]["authUrl"].as_str()) else {
            return Err(OAuthError::provider("CodeBuddy", format!("login failed: {}", d["msg"].as_str().unwrap_or("no state"))));
        };
        (state.to_string(), String::new(), url.to_string(), 5, 600)
    } else if provider == "glm-coding" {
        // A random poll token proves we started this flow; kept in the verifier slot for polling.
        let poll_token = hex::encode(rand::random::<[u8; 32]>());
        let d = zai_data(
            json_of(client.post(ZCODE_INIT_URL).bearer_auth(&poll_token).json(&json!({ "provider": "zai" })), "Z.ai").await?,
            "login",
        )?;
        let (Some(flow), Some(url)) = (d["flow_id"].as_str(), d["authorize_url"].as_str()) else {
            return Err(OAuthError::provider("Z.ai", "login response is missing flow_id/authorize_url"));
        };
        code_verifier = Some(poll_token);
        (flow.to_string(), String::new(), url.to_string(), d["poll_interval_sec"].as_u64().unwrap_or(3), 600)
    } else if provider == "kilocode" {
        let res = client
            .post(KILO_CODES_URL)
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .map_err(OAuthError::transport("Kilo Code"))?;
        if !res.status().is_success() {
            return Err(OAuthError::provider("Kilo Code", format!("device authorization failed: HTTP {}", res.status())));
        }
        let d: Value = res.json().await.map_err(OAuthError::transport("Kilo Code"))?;
        let code = d["code"].as_str().unwrap_or("").to_string();
        let url = d["verificationUrl"].as_str().unwrap_or("https://app.kilo.ai/device-auth").to_string();
        // Kilo polls by the long code; the page shows the short one from the URL
        let shown = url.rsplit("code=").next().filter(|_| url.contains("code=")).unwrap_or(&code).to_string();
        (code, shown, url, 3, d["expiresIn"].as_u64().unwrap_or(300))
    } else {
        let DeviceCfg { client_id, device_url, scope, headers, .. } =
            device_cfg(provider, &device_id).ok_or_else(|| OAuthError::Unsupported { provider: provider.to_string() })?;
        let mut form = vec![("client_id", client_id)];
        if let Some(sc) = scope {
            form.push(("scope", sc));
        }
        if provider == "grok-cli" {
            form.push(("referrer", "grok-build"));
        }
        let d = post_form_json(client, device_url, &form, &headers).await?;
        if let Some(err) = d.get("error").and_then(|v| v.as_str()) {
            return Err(OAuthError::provider(provider, d["error_description"].as_str().unwrap_or(err).to_string()));
        }
        let user_code = d["user_code"].as_str().unwrap_or("").to_string();
        let uri = d["verification_uri_complete"]
            .as_str()
            .or(d["verification_uri"].as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("https://www.kimi.com/code/authorize_device?user_code={user_code}"));
        (
            d["device_code"].as_str().unwrap_or("").to_string(),
            user_code,
            uri,
            d["interval"].as_u64().unwrap_or(5),
            d["expires_in"].as_u64().unwrap_or(900),
        )
    };
    if device_code.is_empty() {
        return Err(OAuthError::provider(provider, "device authorization response is missing the device code".to_string()));
    }

    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: provider.to_string(),
        account_id,
        kind: "device".to_string(),
        code_verifier,
        device_code: Some(device_code),
        device_id: Some(device_id),
        interval,
        expires_at: Instant::now() + Duration::from_secs(expires_in),
    });

    Ok(json!({
        "kind": "device",
        "session_id": session_id,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "interval": interval,
        "expires_in": expires_in
    }))
}

pub async fn poll_device_flow(client: &Client, mgr: &OAuthManager, store: &GatewayStore, session_id: &str) -> Result<Value, OAuthError> {
    let session = mgr.get_session(session_id).ok_or(OAuthError::SessionNotFound)?;
    if !mgr.poll_allowed(session_id) {
        return Ok(json!({ "status": "pending" }));
    }
    let device_code = session.device_code.clone().unwrap_or_default();
    let device_id = session.device_id.clone().unwrap_or_default();
    let provider = session.provider.as_str();

    let cred = if provider == "kiro" {
        let oidc_client: Value = session.code_verifier.as_deref().and_then(|v| serde_json::from_str(v).ok()).unwrap_or(json!({}));
        let r = client
            .post(format!("{}/token", kiro_oidc(KIRO_REGION)))
            .json(&json!({
                "clientId": oidc_client["client_id"], "clientSecret": oidc_client["client_secret"],
                "deviceCode": device_code, "grantType": "urn:ietf:params:oauth:grant-type:device_code",
            }))
            .send()
            .await
            .map_err(OAuthError::transport("Kiro"))?;
        let t: Value = r.json().await.unwrap_or(json!({}));
        match t["error"].as_str() {
            Some("authorization_pending") => return Ok(json!({ "status": "pending" })),
            Some("slow_down") => {
                let i = session.interval + 5;
                mgr.slow_down(session_id, i);
                return Ok(json!({ "status": "pending", "interval": i }));
            }
            Some("expired_token") => {
                mgr.remove_session(session_id);
                return Ok(json!({ "status": "expired", "error": "Login timed out. Please try again." }));
            }
            Some(e) => {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider("Kiro", t["error_description"].as_str().unwrap_or(e).to_string()));
            }
            None => {}
        }
        let Some(access) = t["accessToken"].as_str() else { return Ok(json!({ "status": "pending" })) };
        json!({
            "access_token": access, "refresh_token": t["refreshToken"],
            "expires_at": t["expiresIn"].as_i64().map(|s| now_ms() + s * 1000),
            "client_id": oidc_client["client_id"], "client_secret": oidc_client["client_secret"],
            "region": KIRO_REGION, "auth_method": "builder-id",
        })
    } else if provider.starts_with("minimax-code") {
        let (acct, _) = minimax_hosts(provider);
        let verifier = session.code_verifier.clone().unwrap_or_default();
        let t = post_form_json(
            client,
            &format!("{acct}/oauth2/token"),
            &[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", &device_code),
                ("user_code", &device_code),
                ("client_id", MINIMAX_CODE_CLIENT_ID),
                ("code_verifier", &verifier),
            ],
            &[],
        )
        .await?;
        let state = t["status"].as_str().or(t["error"].as_str()).unwrap_or("");
        match state {
            "pending" | "authorization_pending" => return Ok(json!({ "status": "pending" })),
            "slow_down" => {
                let i = session.interval + 5;
                mgr.slow_down(session_id, i);
                return Ok(json!({ "status": "pending", "interval": i }));
            }
            "expired" | "expired_token" => {
                mgr.remove_session(session_id);
                return Ok(json!({ "status": "expired", "error": "Login timed out. Please try again." }));
            }
            "denied" | "access_denied" => {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider("MiniMax Code", "login denied"));
            }
            _ => {}
        }
        let Some(access_token) = t["access_token"].as_str() else {
            if t["error"].is_string() {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider("MiniMax Code", t["error_description"].as_str().unwrap_or(state).to_string()));
            }
            return Ok(json!({ "status": "pending" }));
        };
        let claims = extract_jwt_claims(access_token).unwrap_or(json!({}));
        json!({
            "access_token": access_token, "refresh_token": t["refresh_token"],
            "expires_at": t["expires_in"].as_i64().map(|s| now_ms() + s * 1000),
            "email": claims["email"].as_str().or(claims["name"].as_str()),
        })
    } else if provider.starts_with("codebuddy") {
        let cb = codebuddy(provider);
        let r = codebuddy_auth(client.get(format!("https://{}/v2/plugin/auth/token", cb.host)), &cb)
            .query(&[("state", device_code.as_str())])
            .header("X-No-Authorization", "true")
            .header("X-No-User-Id", "true")
            .header("X-No-Enterprise-Id", "true")
            .header("X-No-Department-Info", "true");
        let d = json_of(r, "CodeBuddy").await?;
        match (d["code"].as_i64(), d["data"]["accessToken"].as_str()) {
            (Some(0), Some(at)) => {
                let claims = extract_jwt_claims(at).unwrap_or(json!({}));
                json!({
                    "access_token": at, "refresh_token": d["data"]["refreshToken"],
                    "expires_at": now_ms() + d["data"]["expiresIn"].as_i64().unwrap_or(86_400) * 1000,
                    "email": claims["email"].as_str().or(claims["preferred_username"].as_str()).or(claims["name"].as_str()),
                })
            }
            // 11217 = the user has not finished signing in yet.
            (Some(11217), _) | (Some(0), None) => return Ok(json!({ "status": "pending" })),
            _ => {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider("CodeBuddy", d["msg"].as_str().unwrap_or("login failed").to_string()));
            }
        }
    } else if provider == "glm-coding" {
        let poll_token = session.code_verifier.clone().unwrap_or_default();
        let d = zai_data(
            json_of(client.get(format!("{ZCODE_POLL_URL}/{}", urlencoding_encode(&device_code))).bearer_auth(&poll_token), "Z.ai").await?,
            "login",
        )?;
        match d["status"].as_str() {
            Some("ready") => {}
            Some("failed") => {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider("Z.ai", "login was cancelled or failed"));
            }
            _ => return Ok(json!({ "status": "pending" })),
        }
        let zai = &d["zai"];
        let Some(zai_token) =
            zai["access_token"].as_str().or(zai["accessToken"].as_str()).or(d["accessToken"].as_str()).or(d["access_token"].as_str())
        else {
            mgr.remove_session(session_id);
            return Err(OAuthError::provider("Z.ai", "login returned no access token"));
        };
        let key = match zai_plan_key(client, zai_token).await {
            Ok(k) => k,
            Err(e) => {
                mgr.remove_session(session_id);
                return Err(e);
            }
        };
        // The plan key is long-lived and Z.ai has no refresh grant: expiry means logging in again.
        json!({ "access_token": key, "email": d["user"]["email"].as_str().or(d["user"]["name"].as_str()) })
    } else if provider == "kilocode" {
        // Kilo answers 202 while waiting, 403 when denied, 410 when the code expired.
        let res = client.get(format!("{KILO_CODES_URL}/{device_code}")).send().await.map_err(OAuthError::transport("Kilo Code"))?;
        match res.status().as_u16() {
            202 => return Ok(json!({ "status": "pending" })),
            403 => {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider("Kilo Code", "login denied"));
            }
            410 => {
                mgr.remove_session(session_id);
                return Ok(json!({ "status": "expired", "error": "Login timed out. Please try again." }));
            }
            s if s >= 400 => {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider("Kilo Code", format!("HTTP {s}")));
            }
            _ => {}
        }
        let d: Value = res.json().await.unwrap_or(json!({}));
        let Some(token) = d["token"].as_str().filter(|_| d["status"] == "approved") else {
            return Ok(json!({ "status": "pending" }));
        };
        let org_id = match client.get(KILO_PROFILE_URL).bearer_auth(token).send().await {
            Ok(r) if r.status().is_success() => {
                r.json::<Value>().await.ok().and_then(|p| p["organizations"][0]["id"].as_str().map(String::from))
            }
            _ => None,
        };
        json!({ "access_token": token, "email": d["userEmail"], "org_id": org_id })
    } else {
        let DeviceCfg { client_id, token_url, headers, .. } =
            device_cfg(provider, &device_id).ok_or_else(|| OAuthError::Unsupported { provider: provider.to_string() })?;
        let t = post_form_json(
            client,
            token_url,
            &[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", device_code.as_str()),
            ],
            &headers,
        )
        .await?;
        match t.get("error").and_then(|v| v.as_str()) {
            Some("authorization_pending") => return Ok(json!({ "status": "pending" })),
            Some("slow_down") => {
                let interval = t["interval"].as_u64().unwrap_or(session.interval + 5);
                mgr.slow_down(session_id, interval);
                return Ok(json!({ "status": "pending", "interval": interval }));
            }
            Some("expired_token") => {
                mgr.remove_session(session_id);
                return Ok(json!({ "status": "expired", "error": "Login timed out. Please try again." }));
            }
            Some(err) => {
                mgr.remove_session(session_id);
                return Err(OAuthError::provider(provider, t["error_description"].as_str().unwrap_or(err).to_string()));
            }
            None => {}
        }
        let Some(access_token) = t["access_token"].as_str() else {
            mgr.remove_session(session_id);
            return Err(OAuthError::provider(provider, "token response has no access_token".to_string()));
        };
        let expires_at = t["expires_in"].as_i64().map(|s| chrono::Utc::now().timestamp_millis() + s * 1000);
        match provider {
            "muse" => mint_muse_key(client, access_token).await?,
            "nous" => {
                let mut cred = json!({ "access_token": access_token, "refresh_token": t["refresh_token"], "expires_at": expires_at });
                // Nous chat prefers a short-lived agent key; the OAuth token still works if minting fails.
                if let Ok(r) =
                    client.post(NOUS_AGENT_KEY_URL).bearer_auth(access_token).json(&json!({ "min_ttl_seconds": 7200 })).send().await
                {
                    if let Ok(j) = r.json::<Value>().await {
                        if let Some(k) = j["api_key"].as_str() {
                            cred["api_key"] = json!(k);
                        }
                    }
                }
                cred
            }
            "grok-cli" => {
                let mut cred = json!({ "access_token": access_token, "refresh_token": t["refresh_token"], "id_token": t["id_token"], "expires_at": expires_at });
                if let Ok(r) = grok_headers(client.get(format!("{GROK_API}/user")), &cred, &Uuid::new_v4().to_string(), 0, "").send().await
                {
                    if let Ok(u) = r.json::<Value>().await {
                        cred["email"] = u["email"].clone();
                        cred["account_id"] = u["userId"].as_str().or(u["principalId"].as_str()).map(|s| json!(s)).unwrap_or(Value::Null);
                        cred["plan"] = u["subscriptionTier"].clone();
                    }
                }
                if cred["email"].is_null() {
                    let claims = t["id_token"].as_str().and_then(extract_jwt_claims).unwrap_or(json!({}));
                    cred["email"] = claims["email"].clone();
                }
                cred
            }
            _ => {
                let claims = extract_jwt_claims(access_token).unwrap_or(json!({}));
                let email = claims["email"].as_str().or(claims["name"].as_str()).or(claims["sub"].as_str());
                json!({ "access_token": access_token, "refresh_token": t["refresh_token"], "expires_at": expires_at, "device_id": device_id, "email": email })
            }
        }
    };

    let email = cred["email"].as_str().map(String::from);
    store.update_or_save_account(provider, &cred, None, email.as_deref(), session.account_id.as_deref()).map_err(OAuthError::Store)?;
    mgr.remove_session(session_id);
    Ok(json!({ "status": "done" }))
}
