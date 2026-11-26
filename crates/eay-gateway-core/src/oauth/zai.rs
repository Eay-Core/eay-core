//! Z.ai GLM Coding Plan: ZCode CLI login exchanged for a coding-plan API key.

use super::error::OAuthError;

use super::device::json_of;
use super::urlencoding_encode;
use reqwest::Client;
use serde_json::{json, Value};

pub(super) const ZCODE_INIT_URL: &str = "https://zcode.z.ai/api/v1/oauth/cli/init";
pub(super) const ZCODE_POLL_URL: &str = "https://zcode.z.ai/api/v1/oauth/cli/poll";
pub(super) const ZAI_API: &str = "https://api.z.ai";
const ZAI_PLAN_KEY_NAME: &str = "zcode-api-key";

/// Z.ai business endpoints answer `{code, msg, data}`; code 0/200 (or none) is success.
pub(super) fn zai_data(v: Value, what: &str) -> Result<Value, OAuthError> {
    let ok = match &v["code"] {
        Value::Null => true,
        Value::Number(n) => matches!(n.as_i64(), Some(0 | 200)),
        Value::String(s) => s == "0" || s == "200",
        _ => false,
    };
    if !ok || v["success"] == false {
        return Err(OAuthError::provider("Z.ai", format!("{what}: {}", v["msg"].as_str().unwrap_or("request failed"))));
    }
    Ok(if v["data"].is_null() { v } else { v["data"].clone() })
}

/// Z.ai OAuth token → business JWT → the account's `zcode-api-key` (created if missing) as `<key>.<secret>`.
pub(super) async fn zai_plan_key(client: &Client, zai_token: &str) -> Result<String, OAuthError> {
    let login = zai_data(
        json_of(client.post(format!("{ZAI_API}/api/auth/z/login")).json(&json!({ "token": zai_token })), "Z.ai login").await?,
        "login",
    )?;
    let biz = login["access_token"]
        .as_str()
        .or(login["accessToken"].as_str())
        .ok_or_else(|| OAuthError::provider("Z.ai", "login returned no token"))?
        .to_string();
    let info = zai_data(
        json_of(client.get(format!("{ZAI_API}/api/biz/customer/getCustomerInfo")).bearer_auth(&biz), "Z.ai account").await?,
        "account",
    )?;
    // Personal (non-team, projectType != "2") project, preferring the default one.
    let is_default = |n: &Value| {
        let n = n.as_str().unwrap_or("").to_lowercase();
        n.contains("默认") || n == "default"
    };
    let mut best: Option<(String, String, bool)> = None;
    for org in info["organizations"].as_array().into_iter().flatten() {
        let Some(oid) = org["organizationId"].as_str().map(String::from).or_else(|| org["organizationId"].as_i64().map(|i| i.to_string()))
        else {
            continue;
        };
        for p in org["projects"].as_array().into_iter().flatten() {
            if p["projectType"].to_string().trim_matches('"') == "2" {
                continue;
            }
            let Some(pid) = p["projectId"].as_str().map(String::from).or_else(|| p["projectId"].as_i64().map(|i| i.to_string())) else {
                continue;
            };
            let preferred = is_default(&org["organizationName"]) && is_default(&p["projectName"]);
            if best.is_none() || (preferred && !best.as_ref().is_some_and(|b| b.2)) {
                best = Some((oid.clone(), pid, preferred));
            }
        }
    }
    let (oid, pid, _) = best.ok_or_else(|| OAuthError::provider("Z.ai", "No organization/project found for the coding plan"))?;
    let keys_url = format!("{ZAI_API}/api/biz/v1/organization/{oid}/projects/{pid}/api_keys");
    let keys = zai_data(json_of(client.get(&keys_url).bearer_auth(&biz), "Z.ai keys").await?, "keys")?;
    let existing = keys.as_array().and_then(|a| a.iter().find(|k| k["name"] == ZAI_PLAN_KEY_NAME).cloned());
    let entry = match existing {
        Some(e) => e,
        None => zai_data(
            json_of(client.post(&keys_url).bearer_auth(&biz).json(&json!({ "name": ZAI_PLAN_KEY_NAME })), "Z.ai key create").await?,
            "key create",
        )?,
    };
    let key = entry["apiKey"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OAuthError::provider("Z.ai", "returned no apiKey"))?
        .to_string();
    let secret = zai_data(
        json_of(client.get(format!("{keys_url}/copy/{}", urlencoding_encode(&key))).bearer_auth(&biz), "Z.ai key copy").await?,
        "key copy",
    )?;
    let secret = secret["secretKey"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OAuthError::provider("Z.ai", "returned no secretKey"))?;
    Ok(format!("{key}.{secret}"))
}
