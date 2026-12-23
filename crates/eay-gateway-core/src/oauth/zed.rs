//! Zed hosted models (cloud.zed.dev). Zed has no OAuth client: we generate an RSA keypair, the user
//! signs in at zed.dev, and Zed redirects to our local port with the access token encrypted to our
//! public key. Chat uses a short-lived LLM token minted from that access token.
use super::error::OAuthError;

use super::{spawn_callback_listener, urlencoding_decode, urlencoding_encode, OAuthManager, OAuthSession};
use crate::store::GatewayStore;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use reqwest::Client;
use rsa::pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey, EncodeRsaPublicKey, LineEnding};
use rsa::{Oaep, Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

const ZED_WEB: &str = "https://zed.dev";
pub const ZED_CLOUD: &str = "https://cloud.zed.dev";
const ZED_PORT: u16 = 54548;
/// LLM tokens live about an hour; renew a bit early.
const LLM_TOKEN_TTL_MS: i64 = 50 * 60 * 1000;
/// shortcut: pinned client version; bump it if Zed starts rejecting old clients.
const ZED_VERSION: &str = "0.200.0";

pub async fn start_zed_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    account_id: Option<String>,
) -> Result<Value, OAuthError> {
    // 2048-bit keygen takes a moment; keep it off the async workers.
    let key = tokio::task::spawn_blocking(|| RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048))
        .await
        .map_err(|e| OAuthError::provider("Zed", e.to_string()))?
        .map_err(|e| OAuthError::provider("Zed", e.to_string()))?;
    let public = RsaPublicKey::from(&key).to_pkcs1_der().map_err(|e| OAuthError::provider("Zed", e.to_string()))?;
    let pem = key.to_pkcs1_pem(LineEnding::LF).map_err(|e| OAuthError::provider("Zed", e.to_string()))?.to_string();
    let system_id = Uuid::new_v4().to_string();
    let auth_url = format!(
        "{ZED_WEB}/native_app_signin?native_app_port={ZED_PORT}&native_app_public_key={}&system_id={system_id}",
        urlencoding_encode(&URL_SAFE.encode(public.as_bytes()))
    );
    let session_id = Uuid::new_v4().to_string();
    mgr.insert_session(OAuthSession {
        id: session_id.clone(),
        provider: "zed".into(),
        account_id: account_id.clone(),
        kind: "redirect".into(),
        code_verifier: Some(pem),
        device_code: None,
        device_id: Some(system_id),
        interval: 3,
        expires_at: Instant::now() + Duration::from_secs(900),
    });
    spawn_callback_listener(ZED_PORT, session_id.clone(), "zed".into(), client.clone(), mgr.clone(), store.clone(), account_id);
    Ok(json!({ "kind": "redirect", "session_id": session_id, "auth_url": auth_url, "auto_callback": true }))
}

/// Decrypts the callback token: OAEP-SHA256 first, then PKCS#1 v1.5 (older Zed servers).
fn decrypt_token(pem: &str, encrypted: &str) -> Result<String, OAuthError> {
    let key = RsaPrivateKey::from_pkcs1_pem(pem).map_err(|e| OAuthError::provider("Zed", e.to_string()))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(encrypted.trim_end_matches('='))
        .map_err(|e| OAuthError::provider("Zed", format!("token is not base64: {e}")))?;
    let plain = key
        .decrypt(Oaep::new::<sha2::Sha256>(), &bytes)
        .or_else(|_| key.decrypt(Pkcs1v15Encrypt, &bytes))
        .map_err(|e| OAuthError::provider("Zed", format!("cannot decrypt token: {e}")))?;
    // v1.5 has no integrity check: a wrong key yields garbage, which is not valid UTF-8.
    String::from_utf8(plain).map_err(|_| OAuthError::provider("Zed", "decrypted token is not valid text; start the login again"))
}

fn user_auth(r: reqwest::RequestBuilder, cred: &Value) -> reqwest::RequestBuilder {
    let r =
        r.header("Authorization", format!("{} {}", cred["user_id"].as_str().unwrap_or(""), cred["access_token"].as_str().unwrap_or("")));
    match cred["system_id"].as_str() {
        Some(s) => r.header("x-zed-system-id", s),
        None => r,
    }
}

fn id_of(v: &Value) -> Option<String> {
    v.as_str()
        .map(String::from)
        .or_else(|| v[0].as_str().map(String::from))
        .or_else(|| v["id"].as_str().map(String::from))
        .or_else(|| v.as_i64().map(|i| i.to_string()))
}

/// The callback query is `user_id=…&access_token=<encrypted>`.
pub async fn complete_zed_flow(
    client: &Client,
    mgr: &OAuthManager,
    store: &GatewayStore,
    session_id: &str,
    query: &str,
    target_account_id: Option<&str>,
) -> Result<(), OAuthError> {
    let session = mgr.get_session(session_id).ok_or(OAuthError::SessionNotFound)?;
    let field =
        |name: &str| query.split('&').find_map(|p| p.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| urlencoding_decode(v)));
    let (Some(user_id), Some(encrypted)) = (field("user_id"), field("access_token")) else {
        return Err(OAuthError::provider("Zed", "callback is missing user_id or access_token"));
    };
    let token = decrypt_token(session.code_verifier.as_deref().unwrap_or(""), &encrypted)?;
    let mut cred = json!({ "access_token": token, "user_id": user_id, "system_id": session.device_id });
    let me: Value =
        match user_auth(client.get(format!("{ZED_CLOUD}/client/users/me")), &cred).header("Accept", "application/json").send().await {
            Ok(r) if r.status().is_success() => r.json().await.unwrap_or(json!({})),
            _ => json!({}),
        };
    let user = if me["user"].is_object() { &me["user"] } else { &me };
    let orgs = me["organizations"].as_array().or(user["organizations"].as_array());
    let org = id_of(&user["default_organization_id"])
        .or_else(|| id_of(&me["default_organization_id"]))
        .or_else(|| orgs.and_then(|o| o.iter().find(|x| x["is_personal"] == true).or(o.first())).and_then(|o| id_of(&o["id"])));
    cred["org_id"] = json!(org);
    let email = user["email"].as_str().or(user["github_login"].as_str()).or(user["name"].as_str()).map(String::from);
    cred["email"] = json!(email);
    store.update_or_save_account("zed", &cred, None, email.as_deref(), target_account_id).map_err(OAuthError::Store)?;
    mgr.remove_session(session_id);
    Ok(())
}

/// Mints a fresh LLM token into `cred` when it is missing, expiring, or `force`d. Returns whether it changed.
pub async fn ensure_llm_token(client: &Client, cred: &mut Value, force: bool, now_ms: i64) -> Result<bool, OAuthError> {
    let fresh = cred["llm_token"].is_string() && cred["llm_expires_at"].as_i64().is_some_and(|e| e > now_ms);
    if fresh && !force {
        return Ok(false);
    }
    let org =
        cred["org_id"].as_str().ok_or_else(|| OAuthError::provider("Zed", "no organization on this account; log in again"))?.to_string();
    let r = user_auth(client.post(format!("{ZED_CLOUD}/client/llm_tokens")), cred)
        .header("Accept", "application/json")
        .json(&json!({ "organization_id": org }))
        .send()
        .await
        .map_err(OAuthError::transport("Zed"))?;
    if r.status().as_u16() == 401 {
        return Err(OAuthError::expired("Zed", None));
    }
    let v: Value = r.error_for_status().map_err(OAuthError::transport("Zed"))?.json().await.map_err(OAuthError::transport("Zed"))?;
    let tok = id_of(&v["token"])
        .or_else(|| v["token"]["value"].as_str().map(String::from))
        .ok_or_else(|| OAuthError::provider("Zed", "returned no LLM token"))?;
    cred["llm_token"] = json!(tok);
    cred["llm_expires_at"] = json!(now_ms + LLM_TOKEN_TTL_MS);
    Ok(true)
}

/// Which upstream Zed fronts for a model, as Zed's wire value.
/// shortcut: inferred from the model name instead of Zed's catalog; wrong only for odd model ids.
fn upstream_of(model: &str) -> &'static str {
    let m = model.to_lowercase();
    if m.contains("claude") {
        "anthropic"
    } else if m.contains("gemini") {
        "google"
    } else if m.contains("grok") {
        "x_ai"
    } else {
        "open_ai"
    }
}

pub fn chat_request(client: &Client, cred: &Value, model: &str, body: &Value) -> (reqwest::RequestBuilder, &'static str) {
    let provider = upstream_of(model);
    let (provider_request, kind) = match provider {
        "anthropic" => {
            let mut b = crate::translate::openai_to_anthropic(body, model);
            b["stream"] = json!(true);
            (b, "zed-claude")
        }
        "google" => {
            let mut b = crate::translate::openai_to_gemini(body, model, None)["request"].clone();
            // Zed's Gemini backend uses Vertex safety names; let it apply its own.
            if let Some(o) = b.as_object_mut() {
                o.remove("safetySettings");
            }
            (b, "zed-gemini")
        }
        "open_ai" => {
            let mut b = crate::translate::openai_to_codex(body, model);
            if let Some(o) = b.as_object_mut() {
                o.remove("include");
            }
            b["stream"] = json!(true);
            (b, "zed-codex")
        }
        _ => {
            let mut b = body.clone();
            crate::translate::strip_gateway_fields(&mut b);
            crate::translate::strip_unsupported_reasoning(&mut b, model);
            b["model"] = json!(model);
            b["stream"] = json!(true);
            (b, "zed-openai")
        }
    };
    let payload =
        json!({ "thread_id": Uuid::new_v4().to_string(), "provider": provider, "model": model, "provider_request": provider_request });
    let r = client
        .post(format!("{ZED_CLOUD}/completions"))
        .bearer_auth(cred["llm_token"].as_str().unwrap_or(""))
        .header("Accept", "application/x-ndjson, text/event-stream, */*")
        .header("x-zed-version", ZED_VERSION)
        .header("x-zed-client-supports-status-messages", "true")
        .header("x-zed-client-supports-stream-ended-request-completion-status", "true")
        .header("x-zed-client-supports-x-ai", "true")
        .json(&payload);
    (r, kind)
}

pub fn models_request(client: &Client, cred: &Value) -> reqwest::RequestBuilder {
    client
        .get(format!("{ZED_CLOUD}/models"))
        .bearer_auth(cred["llm_token"].as_str().unwrap_or(""))
        .header("x-zed-client-supports-x-ai", "true")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decrypts_a_token_encrypted_to_our_key() {
        let key = RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 1024).unwrap();
        let pem = key.to_pkcs1_pem(LineEnding::LF).unwrap().to_string();
        let public = RsaPublicKey::from(&key);
        for oaep in [true, false] {
            let enc = if oaep {
                public.encrypt(&mut rsa::rand_core::OsRng, Oaep::new::<sha2::Sha256>(), b"tok-123").unwrap()
            } else {
                public.encrypt(&mut rsa::rand_core::OsRng, Pkcs1v15Encrypt, b"tok-123").unwrap()
            };
            assert_eq!(decrypt_token(&pem, &URL_SAFE.encode(&enc)).unwrap(), "tok-123");
        }
    }

    #[test]
    fn routes_models_to_their_upstream() {
        assert_eq!(upstream_of("claude-sonnet-4-5"), "anthropic");
        assert_eq!(upstream_of("gemini-2.5-pro"), "google");
        assert_eq!(upstream_of("grok-4"), "x_ai");
        assert_eq!(upstream_of("gpt-5"), "open_ai");
        let (r, kind) = chat_request(&Client::new(), &json!({"llm_token":"t"}), "claude-sonnet-4-5", &json!({"messages":[]}));
        assert_eq!(kind, "zed-claude");
        let body: Value = serde_json::from_slice(r.build().unwrap().body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["provider"], "anthropic");
    }
}
