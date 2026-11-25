//! Generic MCP OAuth 2.0 (RFC 9728 Protected Resource Metadata + RFC 8414 Authorization Server
//! Metadata + RFC 7591 Dynamic Client Registration + PKCE S256) for remote HTTP MCP servers
//! such as Linear, Notion, Stripe, Sentry, Supabase, Cloudflare, Vercel, and Slack.

use crate::store::GatewayStore;
use base64::Engine as _;
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn split_origin_and_path(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let Some(scheme_end) = trimmed.find("://") else {
        return Err("MCP server URL must start with http:// or https://".into());
    };
    let rest = &trimmed[scheme_end + 3..];
    match rest.find('/') {
        Some(idx) => {
            let origin = trimmed[..scheme_end + 3 + idx].to_string();
            let path = rest[idx..].to_string();
            Ok((origin, path))
        }
        None => Ok((trimmed.to_string(), String::new())),
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn generate_pkce() -> (String, String) {
    let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    (verifier, challenge)
}

fn extract_resource_metadata_url(www_auth: &str) -> Option<String> {
    let marker = "resource_metadata=\"";
    let start = www_auth.find(marker)? + marker.len();
    let end = www_auth[start..].find('"')? + start;
    let url = www_auth[start..end].trim();
    if url.starts_with("http") {
        Some(url.to_string())
    } else {
        None
    }
}

async fn fetch_json(client: &Client, url: &str) -> Option<Value> {
    let resp = client.get(url).header("Accept", "application/json").timeout(Duration::from_secs(10)).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

struct OAuthMetadata {
    auth_ep: String,
    token_ep: String,
    reg_ep: Option<String>,
    scope: Option<String>,
    userinfo_ep: Option<String>,
    auth_methods: Vec<String>,
}

/// Discovers OAuth endpoints for a remote MCP server using RFC 9728 + RFC 8414.
async fn discover_oauth_metadata(client: &Client, mcp_url: &str) -> Result<OAuthMetadata, String> {
    let (origin, path) = split_origin_and_path(mcp_url)?;
    let mut prm_candidates: Vec<String> = Vec::new();

    // 1. Probe MCP endpoint to catch `WWW-Authenticate: Bearer resource_metadata="..."` if present.
    if let Ok(resp) = client
        .post(mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "eay-gateway", "version": env!("CARGO_PKG_VERSION") }
            }
        }))
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        if let Some(www) = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()) {
            if let Some(meta_url) = extract_resource_metadata_url(www) {
                prm_candidates.push(meta_url);
            }
        }
    }

    if !path.is_empty() {
        prm_candidates.push(format!("{origin}/.well-known/oauth-protected-resource{path}"));
    }
    prm_candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));

    let mut auth_issuer = origin.clone();
    let mut discovered_scope: Option<String> = None;

    for prm_url in prm_candidates {
        if let Some(prm) = fetch_json(client, &prm_url).await {
            if let Some(issuer) = prm["authorization_servers"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                auth_issuer = issuer.trim_end_matches('/').to_string();
            }
            if let Some(scopes) = prm["scopes_supported"].as_array() {
                let list: Vec<&str> = scopes.iter().filter_map(|s| s.as_str()).collect();
                if !list.is_empty() {
                    discovered_scope = Some(list.join(" "));
                }
            }
            break;
        }
    }

    let as_candidates =
        [format!("{auth_issuer}/.well-known/oauth-authorization-server"), format!("{auth_issuer}/.well-known/openid-configuration")];
    for as_url in as_candidates {
        if let Some(meta) = fetch_json(client, &as_url).await {
            let auth_ep = meta["authorization_endpoint"].as_str().map(String::from);
            let token_ep = meta["token_endpoint"].as_str().map(String::from);
            if let (Some(a), Some(t)) = (auth_ep, token_ep) {
                let reg_ep = meta["registration_endpoint"].as_str().map(String::from);
                let userinfo_ep = meta["userinfo_endpoint"].as_str().map(String::from);
                let auth_methods: Vec<String> = meta["token_endpoint_auth_methods_supported"]
                    .as_array()
                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                if discovered_scope.is_none() {
                    if let Some(scopes) = meta["scopes_supported"].as_array() {
                        let list: Vec<&str> = scopes.iter().filter_map(|s| s.as_str()).take(6).collect();
                        if !list.is_empty() {
                            discovered_scope = Some(list.join(" "));
                        }
                    }
                }
                return Ok(OAuthMetadata { auth_ep: a, token_ep: t, reg_ep, scope: discovered_scope, userinfo_ep, auth_methods });
            }
        }
    }

    Err(format!("Could not discover OAuth metadata for {mcp_url}. This server may require a manual Bearer token or custom headers."))
}

fn result_html(ok: bool, msg: &str) -> String {
    let (title, color) = if ok { ("Connected", "#34d399") } else { ("Connection Failed", "#f87171") };
    format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>eay-gateway MCP OAuth</title></head>\
        <body style='margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0d0e11;color:#f4f4f5;font-family:system-ui,sans-serif;'>\
        <div style='max-width:440px;padding:28px 32px;border-radius:12px;border:1px solid #27272a;background:#14151a;text-align:center;'>\
        <h2 style='margin:0 0 10px;color:{color};'>{title}</h2>\
        <p style='margin:0;color:#a1a1aa;font-size:14px;line-height:1.5;'>{msg}</p>\
        </div></body></html>"
    )
}

/// Starts a generic MCP OAuth 2.0 browser sign-in flow:
/// discovers endpoints, registers a dynamic OAuth client, binds a loopback callback server,
/// and returns `{ kind: "redirect", auth_url, redirect_uri, server_name }`.
pub async fn start_mcp_oauth(client: &Client, store: &GatewayStore, name: &str, mcp_url: &str) -> Result<Value, String> {
    let clean_name = name.trim();
    let clean_url = mcp_url.trim();
    if clean_name.is_empty() {
        return Err("MCP server name is required".into());
    }
    if !(clean_url.starts_with("http://") || clean_url.starts_with("https://")) {
        return Err("MCP server URL must start with http:// or https://".into());
    }

    let OAuthMetadata { auth_ep, token_ep, reg_ep, scope, userinfo_ep, auth_methods } = discover_oauth_metadata(client, clean_url).await?;

    let listener =
        tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| format!("Failed to bind local OAuth callback port: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("Local callback addr error: {e}"))?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    // Pick token_endpoint_auth_method supported by the server (default to "none" for public PKCE clients).
    let chosen_auth_method = if auth_methods.is_empty() || auth_methods.iter().any(|m| m == "none") {
        "none"
    } else if auth_methods.iter().any(|m| m == "client_secret_post") {
        "client_secret_post"
    } else if auth_methods.iter().any(|m| m == "client_secret_basic") {
        "client_secret_basic"
    } else {
        "none"
    };

    // Dynamic Client Registration (RFC 7591)
    let mut client_id = "eay-gateway".to_string();
    let mut client_secret: Option<String> = None;
    if let Some(reg_url) = reg_ep {
        let resp = client
            .post(&reg_url)
            .header("Accept", "application/json")
            .json(&json!({
                "client_name": "eay-gateway",
                "redirect_uris": [redirect_uri],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": chosen_auth_method
            }))
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .map_err(|e| format!("OAuth dynamic client registration failed: {e}"))?;

        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(cid) = v["client_id"].as_str().filter(|s| !s.is_empty()) {
                    client_id = cid.to_string();
                }
                client_secret = v["client_secret"].as_str().filter(|s| !s.is_empty()).map(String::from);
            }
        } else {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let detail: String = body.trim().chars().take(160).collect();
            return Err(format!(
                "OAuth client registration rejected by server (HTTP {status}: {detail}). This provider restricts OAuth to allowlisted clients — use its local MCP server or an API key / manual token instead."
            ));
        }
    }

    let (code_verifier, code_challenge) = generate_pkce();
    let state = Uuid::new_v4().to_string();

    let sep = if auth_ep.contains('?') { '&' } else { '?' };
    let mut auth_url = format!(
        "{auth_ep}{sep}response_type=code&client_id={}&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state={}&resource={}",
        url_encode(&client_id),
        url_encode(&redirect_uri),
        url_encode(&code_challenge),
        url_encode(&state),
        url_encode(clean_url),
    );
    if let Some(ref sc) = scope {
        auth_url.push_str(&format!("&scope={}", url_encode(sc)));
    }

    let bg_client = client.clone();
    let bg_store = store.clone();
    let bg_name = clean_name.to_string();
    let bg_url = clean_url.to_string();
    let bg_redirect = redirect_uri.clone();
    let bg_state = state;

    tokio::spawn(async move {
        let timeout = tokio::time::sleep(Duration::from_secs(600));
        tokio::pin!(timeout);
        loop {
            tokio::select! {
                _ = &mut timeout => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { continue };
                    let mut buf = [0u8; 4096];
                    let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await else { continue };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let method = first.split_whitespace().next().unwrap_or("");
                    if method == "OPTIONS" {
                        let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: *\r\nAccess-Control-Allow-Private-Network: true\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.flush().await;
                        continue;
                    }
                    let path_and_query = first.split_whitespace().nth(1).unwrap_or("");
                    let Some(q_pos) = path_and_query.find('?') else { continue };
                    let query = &path_and_query[q_pos + 1..];
                    let mut code: Option<String> = None;
                    let mut cb_state: Option<String> = None;
                    let mut err_msg: Option<String> = None;
                    for pair in query.split('&') {
                        if let Some((k, v)) = pair.split_once('=') {
                            let val = url_decode(v);
                            match k {
                                "code" => code = Some(val),
                                "state" => cb_state = Some(val),
                                "error" | "error_description" => err_msg = Some(val),
                                _ => {}
                            }
                        }
                    }

                    let reply = if let Some(err) = err_msg {
                        (400u16, result_html(false, &format!("Authorization cancelled: {err}")))
                    } else if cb_state.as_deref() != Some(bg_state.as_str()) {
                        (400u16, result_html(false, "State mismatch; please try signing in again."))
                    } else if let Some(auth_code) = code {
                        let mut form: Vec<(&str, String)> = vec![
                            ("grant_type", "authorization_code".into()),
                            ("code", auth_code),
                            ("redirect_uri", bg_redirect.clone()),
                            ("client_id", client_id.clone()),
                            ("code_verifier", code_verifier.clone()),
                            ("resource", bg_url.clone()),
                        ];
                        if let Some(ref sec) = client_secret {
                            form.push(("client_secret", sec.clone()));
                        }
                        match bg_client
                            .post(&token_ep)
                            .header("Accept", "application/json")
                            .form(&form)
                            .timeout(Duration::from_secs(15))
                            .send()
                            .await
                        {
                            Ok(r) if r.status().is_success() => match r.json::<Value>().await {
                                Ok(tok) => {
                                    if let Some(at) = tok["access_token"].as_str().filter(|s| !s.is_empty()) {
                                        let mut headers = HashMap::new();
                                        headers.insert("Authorization".to_string(), format!("Bearer {at}"));
                                        let acct_label = extract_account_label(&bg_client, &tok, at, userinfo_ep.as_deref(), &bg_url).await;
                                        match bg_store.save_mcp_server(&bg_name, "http", None, &[], &HashMap::new(), Some(&bg_url), &headers, true) {
                                            Ok(_) => {
                                                bg_store.set_mcp_account_label(&bg_name, acct_label.as_deref());
                                                crate::mcp::shutdown_server(&bg_name);
                                                tracing::info!("[mcp-oauth] Connected MCP server '{bg_name}' (account={:?})", acct_label);
                                                let who = acct_label.as_deref().map(|l| format!(" ({l})")).unwrap_or_default();
                                                (200u16, result_html(true, &format!("<strong>{bg_name}</strong>{who} is now connected to eay-gateway.<br>You can close this tab and return to eay-workspace.")))
                                            }
                                            Err(e) => (500u16, result_html(false, &format!("Failed to save MCP server: {e}"))),
                                        }
                                    } else {
                                        (400u16, result_html(false, "OAuth token response did not include an access_token."))
                                    }
                                }
                                Err(e) => (502u16, result_html(false, &format!("Invalid token response: {e}"))),
                            },
                            Ok(r) => {
                                let status = r.status();
                                let body = r.text().await.unwrap_or_default();
                                (400u16, result_html(false, &format!("Token exchange failed ({status}): {}", body.chars().take(180).collect::<String>())))
                            }
                            Err(e) => (502u16, result_html(false, &format!("Token exchange network error: {e}"))),
                        }
                    } else {
                        continue;
                    };

                    let status_line = if reply.0 == 200 { "200 OK" } else { "400 Bad Request" };
                    let http_resp = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Private-Network: true\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.1.len(),
                        reply.1
                    );
                    let _ = stream.write_all(http_resp.as_bytes()).await;
                    let _ = stream.flush().await;
                    break;
                }
            }
        }
    });

    Ok(json!({
        "kind": "redirect",
        "server_name": clean_name,
        "auth_url": auth_url,
        "redirect_uri": redirect_uri,
        "auto_callback": true
    }))
}

fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _sig = parts.next()?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn pick_identity_from_json(v: &Value) -> Option<String> {
    let email = v["email"]
        .as_str()
        .or_else(|| v["user"]["email"].as_str())
        .or_else(|| v["result"]["email"].as_str())
        .or_else(|| v["data"]["viewer"]["email"].as_str())
        .or_else(|| v["bot"]["owner"]["user"]["person"]["email"].as_str())
        .or_else(|| v["owner"]["user"]["person"]["email"].as_str())
        .or_else(|| v["owner"]["user"]["email"].as_str())
        .or_else(|| v["preferred_username"].as_str())
        .or_else(|| v["upn"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let workspace = v["workspace_name"]
        .as_str()
        .or_else(|| v["team_name"].as_str())
        .or_else(|| v["account_name"].as_str())
        .or_else(|| v["org_name"].as_str())
        .or_else(|| v["bot"]["workspace_name"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let name = v["name"]
        .as_str()
        .or_else(|| v["user"]["username"].as_str())
        .or_else(|| v["user"]["name"].as_str())
        .or_else(|| v["data"]["viewer"]["name"].as_str())
        .or_else(|| v["login"].as_str())
        .or_else(|| v["username"].as_str())
        .or_else(|| v["owner"]["user"]["name"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (workspace, email.or(name)) {
        (Some(w), Some(u)) if !w.eq_ignore_ascii_case(u) => Some(format!("{w} · {u}")),
        (Some(w), _) => Some(w.to_string()),
        (None, Some(u)) => Some(u.to_string()),
        (None, None) => None,
    }
}

/// Best-effort extraction of the connected account identity (email / workspace / username)
/// from the OAuth token response, JWT claims, OIDC `userinfo_endpoint`, or well-known provider profile APIs.
async fn extract_account_label(
    client: &Client,
    tok: &Value,
    access_token: &str,
    userinfo_ep: Option<&str>,
    mcp_url: &str,
) -> Option<String> {
    if let Some(id) = pick_identity_from_json(tok) {
        return Some(id);
    }
    if let Some(id_tok) = tok["id_token"].as_str() {
        if let Some(claims) = decode_jwt_payload(id_tok) {
            if let Some(id) = pick_identity_from_json(&claims) {
                return Some(id);
            }
        }
    }
    if let Some(claims) = decode_jwt_payload(access_token) {
        if let Some(id) = pick_identity_from_json(&claims) {
            return Some(id);
        }
    }
    if let Some(ep) = userinfo_ep {
        if let Ok(resp) =
            client.get(ep).bearer_auth(access_token).header("Accept", "application/json").timeout(Duration::from_secs(5)).send().await
        {
            if resp.status().is_success() {
                if let Ok(info) = resp.json::<Value>().await {
                    if let Some(id) = pick_identity_from_json(&info) {
                        return Some(id);
                    }
                }
            }
        }
    }

    // Fallback: query well-known provider profile endpoints for opaque MCP OAuth tokens.
    let lower = mcp_url.to_ascii_lowercase();
    let probe_req = if lower.contains("vercel.com") {
        Some(client.get("https://api.vercel.com/v2/user").bearer_auth(access_token))
    } else if lower.contains("cloudflare.com") {
        Some(client.get("https://api.cloudflare.com/client/v4/user").bearer_auth(access_token))
    } else if lower.contains("notion.com") {
        Some(client.get("https://api.notion.com/v1/users/me").bearer_auth(access_token).header("Notion-Version", "2022-06-28"))
    } else if lower.contains("github.com") || lower.contains("githubcopilot.com") {
        Some(client.get("https://api.github.com/user").bearer_auth(access_token).header("User-Agent", "eay-gateway"))
    } else if lower.contains("linear.app") {
        Some(client.post("https://api.linear.app/graphql").bearer_auth(access_token).json(&json!({ "query": "{ viewer { email name } }" })))
    } else {
        None
    };

    if let Some(req) = probe_req {
        if let Ok(resp) = req.header("Accept", "application/json").timeout(Duration::from_secs(5)).send().await {
            if resp.status().is_success() {
                if let Ok(info) = resp.json::<Value>().await {
                    if let Some(id) = pick_identity_from_json(&info) {
                        return Some(id);
                    }
                }
            }
        }
    }
    None
}
