use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const GROK_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
pub const GROK_DEVICE_URL: &str = "https://auth.x.ai/oauth2/device/code";
pub const GROK_TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
pub const GROK_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access conversations:read conversations:write";
pub const GROK_API: &str = "https://cli-chat-proxy.grok.com/v1";
pub const GROK_VERSION: &str = "1.0.44";

pub fn grok_device_headers() -> Vec<(&'static str, String)> {
    vec![("User-Agent", format!("grok-pager/{GROK_VERSION} grok-shell/{GROK_VERSION} (linux; x86_64)"))]
}

/// Headers every Grok CLI proxy call carries. `conv` keys a conversation; `turns` counts user turns.
pub fn grok_headers(r: reqwest::RequestBuilder, cred: &Value, conv: &str, turns: usize, model: &str) -> reqwest::RequestBuilder {
    let agent = {
        let h = hex::encode(Sha256::digest(format!("{}grok-cli-agent", cred["account_id"].as_str().unwrap_or("notchi")).as_bytes()));
        format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
    };
    let mut r = r
        .bearer_auth(cred["access_token"].as_str().unwrap_or(""))
        .header("User-Agent", format!("grok-shell/{GROK_VERSION} (linux; x86_64)"))
        .header("x-grok-client-identifier", "grok-shell")
        .header("x-grok-client-version", GROK_VERSION)
        .header("x-grok-session-id", conv)
        .header("x-grok-conv-id", conv)
        .header("x-grok-req-id", Uuid::new_v4().to_string())
        .header("x-grok-turn-idx", turns.to_string())
        .header("x-grok-agent-id", agent)
        .header("x-xai-token-auth", "xai-grok-cli")
        .header("x-grok-client-mode", "headless");
    if !model.is_empty() {
        r = r.header("x-grok-model-override", model);
    }
    if let Some(e) = cred["email"].as_str() {
        r = r.header("x-email", e);
    }
    if let Some(u) = cred["account_id"].as_str() {
        r = r.header("x-userid", u);
    }
    r
}

/// grok-4.5 picks its reasoning effort from a `-low|-medium|-high|-xhigh` suffix.
pub fn grok_model_and_effort(model: &str) -> (String, Option<&'static str>) {
    for lvl in ["xhigh", "high", "medium", "low"] {
        if let Some(base) = model.strip_suffix(&format!("-{lvl}")) {
            if base.starts_with("grok-4.5") {
                return (base.to_string(), Some(lvl));
            }
        }
    }
    let effort = model.starts_with("grok-4.5").then_some("high");
    (model.to_string(), effort)
}
