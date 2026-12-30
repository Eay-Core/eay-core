use crate::error::GatewayError;
use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use eay_gateway_core::engine::{ChatError, ChatOptions, ChatReply, GatewayEngine, NativeRequest, PassthroughPayload, PassthroughReply};
use eay_gateway_core::providers::{OAUTH_PROVIDERS, PROVIDERS};
use eay_gateway_core::store::{VirtualKeyRecord, KEY_PREFIX};
use eay_gateway_core::token_saver;
use eay_gateway_core::translate::{
    anthropic_to_openai, openai_completion_to_anthropic, openai_completion_to_responses, responses_to_openai, OpenAiToAnthropicSse,
    OpenAiToResponsesSse,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};

fn resolve_virtual_key(engine: &GatewayEngine, headers: &HeaderMap) -> Result<Option<VirtualKeyRecord>, GatewayError> {
    let presented = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or(v.strip_prefix("bearer ")))
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match presented {
        // Agents often send a dummy key; only gateway-issued keys are checked.
        Some(secret) if secret.starts_with(KEY_PREFIX) => match engine.store.find_virtual_key(secret) {
            Some(k) if k.enabled => Ok(Some(k)),
            Some(_) => Err(GatewayError::Unauthorized("API key is disabled".into())),
            None => Err(GatewayError::Unauthorized("Invalid API key".into())),
        },
        _ => Ok(None),
    }
}

fn passthrough_response(res: Result<PassthroughReply, ChatError>) -> Response {
    match res {
        Ok(reply) => {
            let mut resp = Response::new(Body::from(reply.body));
            *resp.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::OK);
            if let Ok(ct) = HeaderValue::from_str(&reply.content_type) {
                resp.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            resp
        }
        Err(e) => (StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_GATEWAY), Json(e.body())).into_response(),
    }
}

/// Scans a `multipart/form-data` payload for a simple text field (such as `model`).
fn extract_multipart_field(body: &[u8], field_name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let needle = format!("name=\"{field_name}\"");
    let pos = text.find(&needle)?;
    let after = &text[pos + needle.len()..];
    let body_start = after.find("\r\n\r\n").map(|i| i + 4).or_else(|| after.find("\n\n").map(|i| i + 2))?;
    let rest = &after[body_start..];
    let end = rest.find("\r\n--").or_else(|| rest.find("\n--")).unwrap_or(rest.len());
    let val = rest[..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

/// A short caller tag such as `x-eay-app`. Blank, oversized or non-ASCII values count as not sent.
fn tag_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty() && s.len() <= 64)
}

/// Which app sent this request: `x-eay-app`, an `x-eay-source` only one app sends, the virtual
/// key's name, then a known User-Agent. Self-declared, so use it for reports, never for limits.
pub(super) fn resolve_app(headers: &HeaderMap, key: Option<&VirtualKeyRecord>) -> Option<String> {
    let from_source = || match tag_header(headers, "x-eay-source")? {
        app @ ("eay-workspace" | "eay-notch" | "eay-code" | "eay-battle" | "eay-sweep") => Some(app),
        "workspace" | "eay-workspace-git" => Some("eay-workspace"),
        "battle" | "debate" | "benchmark" => Some("eay-battle"),
        _ => None,
    };
    let from_user_agent = || {
        let ua = headers.get(header::USER_AGENT)?.to_str().ok()?.to_ascii_lowercase();
        if ua.starts_with("claude-cli/") || ua.starts_with("claude-code/") {
            Some("claude-code")
        } else if ua.starts_with("codex") {
            Some("codex")
        } else if ua.starts_with("antigravity/") {
            Some("antigravity")
        } else if ua.contains("cursor/") {
            Some("cursor")
        } else {
            None
        }
    };
    tag_header(headers, "x-eay-app")
        .or_else(from_source)
        .or_else(|| key.map(|k| k.name.trim()).filter(|n| !n.is_empty()))
        .or_else(from_user_agent)
        .map(String::from)
}

fn chat_options_from_headers(headers: &HeaderMap, key: Option<&VirtualKeyRecord>) -> ChatOptions {
    let skills = headers
        .get("x-eay-skills")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect())
        .unwrap_or_default();
    let session_id =
        headers.get("x-eay-session-id").and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let max_context_chars =
        headers.get("x-eay-max-context-chars").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let token_saver = headers.get("x-eay-token-saver").and_then(|v| v.to_str().ok()).and_then(|v| match v.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    });
    let redact_secrets = headers.get("x-eay-redact").and_then(|v| v.to_str().ok()).is_some_and(|v| v == "true" || v == "1");
    // MCP and projects run local commands, so only callers who may use the admin API get them.
    let admin = super::is_admin_caller(headers);
    let mcp_servers = headers
        .get("x-eay-mcp")
        .filter(|_| admin)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect())
        .unwrap_or_default();
    // Lets a client (the console playground) follow its own request on /gateway/events.
    let run_id = headers
        .get("x-eay-run-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .map(String::from);
    let team = headers.get("x-eay-team").and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let project = headers.get("x-eay-project").and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let no_failover =
        headers.get("x-eay-no-failover").and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case("true") || v.trim() == "1");
    let cortex_off = headers.get("x-eay-cortex").and_then(|v| v.to_str().ok()).is_some_and(|v| matches!(v.trim(), "off" | "false" | "0"));
    let web_header = headers.get("x-eay-web-search").and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or("");
    let deep_research = web_header.eq_ignore_ascii_case("deep");
    let web_search = deep_research || web_header.eq_ignore_ascii_case("true") || web_header == "1";
    let source = tag_header(headers, "x-eay-source").map(String::from);
    let header_tool_mode = headers
        .get("x-eay-tool-mode")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| matches!(*s, "all" | "read_only" | "none"))
        .map(String::from);
    let header_approval = headers
        .get("x-eay-approval")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| matches!(*s, "auto" | "manual_for_writes" | "manual"))
        .map(String::from);
    let inherited_policy = if header_tool_mode.is_some() || header_approval.is_some() {
        Some(eay_gateway_core::mcp::ToolPolicy { mode: header_tool_mode, approval: header_approval, ..Default::default() })
    } else {
        None
    };
    ChatOptions {
        skills,
        session_id,
        team,
        project,
        max_context_chars,
        redact_secrets,
        token_saver,
        mcp_servers,
        mcp_allowed: admin,
        run_id,
        no_failover,
        web_search,
        deep_research,
        cortex_off,
        source,
        app: resolve_app(headers, key),
        inherited_policy,
        ..Default::default()
    }
}

/// A presented key must be a valid, enabled virtual key; no key means the local app (anonymous).
pub async fn handle_chat_completions(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> axum::response::Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let opts = chat_options_from_headers(&headers, key.as_ref());
    let echo_run_id = opts.run_id.clone();
    match engine.chat_completions_with_options(key, payload, opts).await {
        Ok(ChatReply::Stream(frames)) => {
            let mut resp = Response::new(Body::from_stream(frames));
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            if let Some(rid) = echo_run_id.and_then(|s| HeaderValue::from_str(&s).ok()) {
                h.insert("x-eay-run-id", rid);
            }
            resp
        }
        Ok(ChatReply::Json(v)) => {
            let routed = v.get("model").and_then(|m| m.as_str()).map(String::from);
            let mut resp = Json(v).into_response();
            let h = resp.headers_mut();
            if let Some(rid) = echo_run_id.and_then(|s| HeaderValue::from_str(&s).ok()) {
                h.insert("x-eay-run-id", rid);
            }
            if let Some(m) = routed.and_then(|s| HeaderValue::from_str(&s).ok()) {
                h.insert("x-eay-routed-model", m);
            }
            resp
        }
        Err(e) => (StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_GATEWAY), Json(e.body())).into_response(),
    }
}

pub async fn handle_images_generations(State(engine): State<GatewayEngine>, headers: HeaderMap, Json(payload): Json<Value>) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let req_model = payload.get("model").and_then(|m| m.as_str()).unwrap_or("openai/dall-e-3").to_string();
    let opts = chat_options_from_headers(&headers, key.as_ref());
    passthrough_response(
        engine.passthrough_openai_post(key, "images/generations", &req_model, PassthroughPayload::Json(payload), &opts).await,
    )
}

pub async fn handle_audio_speech(State(engine): State<GatewayEngine>, headers: HeaderMap, Json(payload): Json<Value>) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let req_model = payload.get("model").and_then(|m| m.as_str()).unwrap_or("openai/tts-1").to_string();
    let opts = chat_options_from_headers(&headers, key.as_ref());
    passthrough_response(engine.passthrough_openai_post(key, "audio/speech", &req_model, PassthroughPayload::Json(payload), &opts).await)
}

#[derive(Deserialize)]
pub struct AudioQuery {
    model: Option<String>,
}

async fn handle_audio_multipart(engine: GatewayEngine, headers: HeaderMap, query: AudioQuery, body: Bytes, endpoint: &str) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("multipart/form-data").to_string();
    let req_model = query.model.or_else(|| extract_multipart_field(&body, "model")).unwrap_or_else(|| "openai/whisper-1".to_string());
    let opts = chat_options_from_headers(&headers, key.as_ref());
    passthrough_response(
        engine.passthrough_openai_post(key, endpoint, &req_model, PassthroughPayload::Raw { content_type, body }, &opts).await,
    )
}

pub async fn handle_audio_transcriptions(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Query(query): Query<AudioQuery>,
    body: Bytes,
) -> Response {
    handle_audio_multipart(engine, headers, query, body, "audio/transcriptions").await
}

pub async fn handle_audio_translations(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Query(query): Query<AudioQuery>,
    body: Bytes,
) -> Response {
    handle_audio_multipart(engine, headers, query, body, "audio/translations").await
}

pub async fn handle_embeddings(State(engine): State<GatewayEngine>, headers: HeaderMap, Json(payload): Json<Value>) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let req_model = payload.get("model").and_then(|m| m.as_str()).unwrap_or("openai/text-embedding-3-small").to_string();
    let opts = chat_options_from_headers(&headers, key.as_ref());
    passthrough_response(engine.passthrough_openai_post(key, "embeddings", &req_model, PassthroughPayload::Json(payload), &opts).await)
}

/// Web search across connected search providers (Tavily, Exa, Brave, Serper, …), normalized results.
pub async fn handle_search(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Json(req): Json<eay_gateway_core::search::SearchRequest>,
) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let res = match engine.admit_rate(key.as_ref()) {
        Ok(()) => eay_gateway_core::search::web_search(&engine, req).await,
        Err(e) => Err(e),
    };
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_GATEWAY), Json(e.body())).into_response(),
    }
}

/// Reads one web page as markdown/text/html through a connected fetch provider (Jina Reader, Firecrawl, …).
pub async fn handle_fetch(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Json(req): Json<eay_gateway_core::search::FetchRequest>,
) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let res = match engine.admit_rate(key.as_ref()) {
        Ok(()) => eay_gateway_core::search::web_fetch(&engine, req).await,
        Err(e) => Err(e),
    };
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_GATEWAY), Json(e.body())).into_response(),
    }
}

/// Adds the provider to a bare Anthropic model name ("claude-sonnet-4-5"): a connected Claude login or
/// Anthropic key, otherwise "auto".
fn with_claude_provider(engine: &GatewayEngine, requested: &str) -> String {
    if requested.contains('/') || requested == "auto" || requested.starts_with("auto+") {
        return requested.to_string();
    }
    let (base, suffix) = requested.split_once('+').map(|(b, s)| (b, Some(s))).unwrap_or((requested, None));
    let has_claude_oauth = engine.store.list_accounts().iter().any(|a| a.provider == "claude" && a.enabled);
    let has_anthropic_key = engine.store.get_provider_key("anthropic").is_some();
    let resolved_base = if base.starts_with("claude") && has_claude_oauth {
        format!("claude/{base}")
    } else if base.starts_with("claude") && has_anthropic_key {
        format!("anthropic/{base}")
    } else {
        "auto".to_string()
    };
    match suffix {
        Some(s) => format!("{resolved_base}+{s}"),
        None => resolved_base,
    }
}

fn anthropic_error(e: &ChatError) -> Response {
    let err_body = json!({ "type": "error", "error": { "type": "api_error", "message": e.message() } });
    (StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_GATEWAY), Json(err_body)).into_response()
}

/// Sends the request to Claude untranslated; None when it has to be translated.
async fn native_messages(
    engine: &GatewayEngine,
    headers: &HeaderMap,
    key: Option<&VirtualKeyRecord>,
    (raw, body, model): (&str, &Value, &str),
    opts: &mut ChatOptions,
    count_tokens: bool,
) -> Option<Response> {
    let sent = |name: &str| {
        let values: Vec<&str> = headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).collect();
        (!values.is_empty()).then(|| values.join(","))
    };
    let req = NativeRequest { raw, body, model, beta: sent("anthropic-beta"), version: sent("anthropic-version"), count_tokens };
    let reply = match engine.native_messages(key, &req, opts).await {
        Ok(reply) => reply?,
        Err(e) => return Some(anthropic_error(&e)),
    };
    let mut resp = Response::new(Body::from_stream(reply.body));
    *resp.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY);
    for (name, value) in reply.headers {
        if let Ok(value) = HeaderValue::from_str(&value) {
            resp.headers_mut().insert(name, value);
        }
    }
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Some(resp)
}

/// The body as text and parsed, after the token saver if that is on. Here, tool results still say whether
/// they are errors; a translated body does not.
fn shorten_outputs(engine: &GatewayEngine, raw: Box<RawValue>, opts: &mut ChatOptions) -> (String, Value) {
    let body: Value = serde_json::from_str(raw.get()).unwrap_or_default();
    let shorter = if engine.token_saver_on(opts) { token_saver::apply_raw(raw.get(), &body) } else { None };
    if let Some((text, saved)) = shorter {
        if let Ok(shorter_body) = serde_json::from_str(&text) {
            opts.saved_chars = Some(saved);
            return (text, shorter_body);
        }
    }
    opts.saved_chars = Some(0);
    (Box::<str>::from(raw).into_string(), body)
}

/// Anthropic-native `/v1/messages` endpoint (used by Claude Code CLI and Anthropic SDKs).
pub async fn handle_anthropic_messages(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Json(raw): Json<Box<RawValue>>,
) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let mut opts = chat_options_from_headers(&headers, key.as_ref());
    let (raw, payload) = shorten_outputs(&engine, raw, &mut opts);
    let requested_model = payload["model"].as_str().unwrap_or("auto").to_string();
    let model = with_claude_provider(&engine, &requested_model);
    let request = (raw.as_str(), &payload, model.as_str());
    if let Some(resp) = native_messages(&engine, &headers, key.as_ref(), request, &mut opts, false).await {
        return resp;
    }
    let mut oa_payload = anthropic_to_openai(&payload);
    oa_payload["model"] = json!(model);

    match engine.chat_completions_with_options(key, oa_payload, opts).await {
        Ok(ChatReply::Stream(frames)) => {
            let mut conv = OpenAiToAnthropicSse::new(requested_model);
            let mapped = frames.map(move |item| match item {
                Ok(bytes) => Ok(Bytes::from(conv.feed_sse_chunk(&String::from_utf8_lossy(&bytes)))),
                Err(e) => conv.finish_answered().map(Bytes::from).ok_or(e),
            });
            let mut resp = Response::new(Body::from_stream(mapped));
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
        Ok(ChatReply::Json(v)) => Json(openai_completion_to_anthropic(&v, &requested_model)).into_response(),
        Err(e) => anthropic_error(&e),
    }
}

/// `/v1/messages/count_tokens`, for Claude targets only. Claude Code estimates when it gets an error.
pub async fn handle_count_tokens(State(engine): State<GatewayEngine>, headers: HeaderMap, Json(raw): Json<Box<RawValue>>) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let mut opts = chat_options_from_headers(&headers, key.as_ref());
    let (raw, payload) = shorten_outputs(&engine, raw, &mut opts);
    let model = with_claude_provider(&engine, payload["model"].as_str().unwrap_or("auto"));
    let request = (raw.as_str(), &payload, model.as_str());
    // Always Some: counting is never translated.
    native_messages(&engine, &headers, key.as_ref(), request, &mut opts, true)
        .await
        .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

/// OpenAI Responses API (`/v1/responses`) handler.
pub async fn handle_responses(State(engine): State<GatewayEngine>, headers: HeaderMap, Json(payload): Json<Value>) -> Response {
    let key = match resolve_virtual_key(&engine, &headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let opts = chat_options_from_headers(&headers, key.as_ref());
    let requested_model = payload.get("model").and_then(|m| m.as_str()).unwrap_or("auto").to_string();
    let oa_payload = responses_to_openai(&payload);
    match engine.chat_completions_with_options(key, oa_payload, opts).await {
        Ok(ChatReply::Stream(frames)) => {
            // Re-encode chat chunks as Responses events; the tail closes the response even if upstream never sent [DONE].
            let conv = std::sync::Arc::new(std::sync::Mutex::new(OpenAiToResponsesSse::new(requested_model)));
            let tail_conv = conv.clone();
            let mapped = frames
                .map(move |item| {
                    item.map(|bytes| {
                        Bytes::from(conv.lock().map(|mut c| c.feed_sse_chunk(&String::from_utf8_lossy(&bytes))).unwrap_or_default())
                    })
                })
                .chain(futures::stream::once(async move { Ok(Bytes::from(tail_conv.lock().map(|mut c| c.finish()).unwrap_or_default())) }));
            let mut resp = Response::new(Body::from_stream(mapped));
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
        Ok(ChatReply::Json(v)) => Json(openai_completion_to_responses(&v, &requested_model)).into_response(),
        Err(e) => (StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_GATEWAY), Json(e.body())).into_response(),
    }
}

/// IDE / admin surfaces this binary ships under `/gateway/*`.
/// Clients (eay-workspace) should treat a missing `capabilities` field as “unknown / legacy core”
/// and a present `false` as explicitly unavailable — never invent features from version alone.
pub fn gateway_capabilities() -> Value {
    // These track the routes wired in `routes/mod.rs` for this build (no cargo feature gates today).
    json!({
        "project_files": true,
        "project_search": true,
        "project_git": true,
        "project_terminal": true,
        "project_pty": true,
        "cortex": true,
        "tasks": true,
        "tasks_github_pull": true,
        "workspace_sessions": true,
        "events": true,
        "mcp": true,
        "agents": true,
        "skills": true,
        "battles": true,
        "tool_connect": true,
        "telegram_account": true,
        "telegram": true,
    })
}

pub async fn handle_health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "admin_auth_required": super::admin_auth_required(),
        "capabilities": gateway_capabilities(),
    }))
}

/// Models of connected providers only (enabled, with an account or key), `auto` modes first.
/// `owned_by` is the provider id so clients can group the list.
pub async fn handle_list_models_v1(State(engine): State<GatewayEngine>) -> Json<Value> {
    let mut data: Vec<Value> =
        engine.auto_model_ids().into_iter().map(|id| json!({ "id": id, "object": "model", "owned_by": "eay-gateway" })).collect();
    let settings = engine.store.get_gateway_settings();
    for id in engine.auto_provider_order(&settings) {
        let (alias, seeds) = match (OAUTH_PROVIDERS.iter().find(|o| o.id == id), PROVIDERS.iter().find(|p| p.id == id)) {
            (Some(o), _) => (o.alias, o.seed_models),
            (None, Some(p)) => (p.alias, p.callable_seeds()),
            _ => continue,
        };
        for m in engine.store.display_models(&id, seeds) {
            data.push(json!({ "id": format!("{alias}/{m}"), "object": "model", "owned_by": id }));
        }
    }
    for agent in engine.store.list_agents().into_iter().filter(|a| a.enabled) {
        data.push(json!({ "id": format!("agent/{}", agent.name), "object": "model", "owned_by": "eay-gateway" }));
    }
    Json(json!({ "object": "list", "data": data }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(sent: &[(&'static str, &str)], key_name: Option<&str>) -> Option<String> {
        let headers = sent.iter().map(|(k, v)| (header::HeaderName::from_static(k), v.parse().unwrap())).collect();
        let dir = tempfile::tempdir().unwrap();
        let store = eay_gateway_core::store::GatewayStore::new(dir.path()).unwrap();
        let key = key_name.map(|n| store.create_virtual_key(n, None, None).unwrap().0);
        resolve_app(&headers, key.as_ref())
    }

    const CLAUDE: (&str, &str) = ("user-agent", "claude-cli/2.1.280 (external, cli)");

    #[test]
    fn the_app_is_the_header_then_the_source_then_the_key_then_the_user_agent() {
        let all = [("x-eay-app", " my-app "), ("x-eay-source", "battle"), CLAUDE];
        assert_eq!(app(&all, Some("ci")).as_deref(), Some("my-app"));
        assert_eq!(app(&all[1..], Some("ci")).as_deref(), Some("eay-battle"));
        assert_eq!(app(&all[2..], Some("ci")).as_deref(), Some("ci"));
        assert_eq!(app(&all[2..], None).as_deref(), Some("claude-code"));
        let agy = ("user-agent", "antigravity/cli/1.6.4 (aidev_client; auth_method=gateway)");
        assert_eq!(app(&[agy], None).as_deref(), Some("antigravity"));
        assert_eq!(app(&[], None), None);
    }

    #[test]
    fn a_source_that_only_names_a_feature_is_not_an_app() {
        assert_eq!(app(&[("x-eay-source", "task-runner")], None), None);
        assert_eq!(app(&[("x-eay-source", "cortex"), CLAUDE], None).as_deref(), Some("claude-code"));
        assert_eq!(app(&[("x-eay-source", "eay-workspace-git")], None).as_deref(), Some("eay-workspace"));
    }

    #[test]
    fn a_blank_or_oversized_app_header_is_ignored() {
        assert_eq!(app(&[("x-eay-app", "  ")], Some("ci")).as_deref(), Some("ci"));
        assert_eq!(app(&[("x-eay-app", &"x".repeat(65))], None), None);
    }

    #[test]
    fn known_user_agents_are_recognised() {
        assert_eq!(app(&[("user-agent", "codex_cli_rs/0.101.0 (Mac OS)")], None).as_deref(), Some("codex"));
        assert_eq!(app(&[("user-agent", "Mozilla/5.0 Cursor/1.7 Electron/34")], None).as_deref(), Some("cursor"));
        assert_eq!(app(&[("user-agent", "curl/8.7.1")], None), None);
    }
}
