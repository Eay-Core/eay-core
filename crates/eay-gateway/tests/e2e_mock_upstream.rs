//! End-to-end: the real gateway router in front of a fake OpenAI-compatible upstream on a local port.
//! Covers the success paths the other tests cannot reach without a provider: streaming, the three
//! client protocols, tool calls, failover and session memory.

#![allow(clippy::unwrap_used)]

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use eay_gateway::core::{GatewayEngine, GatewayStore};
use eay_gateway::gateway_router;
use futures::StreamExt;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// Every request body the fake upstream received, newest last.
type Seen = Arc<Mutex<Vec<Value>>>;

/// Slow subagents in flight right now, and the most there have ever been at once. Counting overlap
/// (instead of timing the request) proves parallelism on a slow CI machine too.
static SLOW_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SLOW_PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Holds back the second half of a "LIVE:<name>" answer until the test releases it.
fn live_gate(name: &str) -> Arc<tokio::sync::Notify> {
    static GATES: std::sync::OnceLock<Mutex<std::collections::HashMap<String, Arc<tokio::sync::Notify>>>> = std::sync::OnceLock::new();
    GATES.get_or_init(Default::default).lock().unwrap().entry(name.to_string()).or_default().clone()
}

fn sse(chunks: &[Value]) -> String {
    let mut s: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    s.push_str("data: [DONE]\n\n");
    s
}

fn chunk(delta: Value, finish: Option<&str>) -> Value {
    json!({ "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "mock-model",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
}

/// Replies "pong" (or a tool call when the request offers a `get_weather` tool), streamed or not.
async fn chat(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.lock().unwrap().push(body.clone());
    let tool_result = body["messages"].as_array().and_then(|m| m.iter().rev().find(|m| m["role"] == "tool")).map(|m| m["content"].clone());
    let wants_tool =
        body["tools"].as_array().is_some_and(|t| t.iter().any(|t| t["function"]["name"] == "get_weather")) && tool_result.is_none();
    // Gateway-side tool loop: call the first offered MCP tool (or `eay_delegate`), then echo what
    // it returned. A subagent's task text starts with "SUB:", and it just answers "sub done".
    let user_text =
        body["messages"].as_array().and_then(|m| m.iter().find(|m| m["role"] == "user")).and_then(|m| m["content"].as_str()).unwrap_or("");
    // A subagent answers directly (it may be offered `delegate` too, but does not use it).
    if user_text.starts_with("HOLD:") && tool_result.is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        return (
            [("content-type", "text/event-stream")],
            sse(&[chunk(json!({ "role": "assistant", "content": "done hold" }), Some("stop"))]),
        )
            .into_response();
    }
    if user_text.starts_with("SLOW:") && tool_result.is_none() {
        // A subagent that takes a while: parallel delegation must overlap these.
        use std::sync::atomic::Ordering::SeqCst;
        let now = SLOW_ACTIVE.fetch_add(1, SeqCst) + 1;
        SLOW_PEAK.fetch_max(now, SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        SLOW_ACTIVE.fetch_sub(1, SeqCst);
        let name = user_text.trim_start_matches("SLOW:").trim().to_string();
        return (
            [("content-type", "text/event-stream")],
            sse(&[chunk(json!({ "role": "assistant", "content": format!("done {name}") }), Some("stop"))]),
        )
            .into_response();
    }
    if user_text.starts_with("SUB:") && tool_result.is_none() {
        return (
            [("content-type", "text/event-stream")],
            sse(&[
                chunk(json!({ "role": "assistant", "content": "sub done" }), Some("stop")),
                json!({ "id": "c1", "model": "mock-model", "choices": [], "usage": { "prompt_tokens": 7, "completion_tokens": 3 } }),
            ]),
        )
            .into_response();
    }
    // "LIVE:" narrates, calls a gateway tool, then answers in two parts; the second part waits until
    // the test has seen the first.
    if let Some(name) = user_text.strip_prefix("LIVE:") {
        let gate = live_gate(name);
        let usage = json!({ "id": "c1", "model": "mock-model", "choices": [], "usage": { "prompt_tokens": 7, "completion_tokens": 3 } });
        if tool_result.is_none() {
            let call = json!({ "tool_calls": [{ "index": 0, "id": "call_v", "type": "function",
                "function": { "name": "mcp__files__read_file", "arguments": "{}" } }] });
            let chunks = [chunk(json!({ "role": "assistant", "content": "Looking." }), None), chunk(call, Some("tool_calls")), usage];
            return ([("content-type", "text/event-stream")], sse(&chunks)).into_response();
        }
        let first = format!("data: {}\n\n", chunk(json!({ "content": "part one" }), None));
        let last = sse(&[chunk(json!({ "content": ", part two" }), Some("stop")), usage]);
        let parts = futures::stream::once(async move { Ok::<_, std::io::Error>(first) }).chain(futures::stream::once(async move {
            gate.notified().await;
            Ok(last)
        }));
        return ([("content-type", "text/event-stream")], Body::from_stream(parts)).into_response();
    }
    // "DRAFT:" answers without reading anything until it is told to research more.
    if user_text.starts_with("DRAFT:") {
        let nudged = body["messages"].to_string().contains("Deep research is not done yet");
        let text = if nudged { "final report" } else { "lazy draft" };
        return ([("content-type", "text/event-stream")], sse(&[chunk(json!({ "content": text }), Some("stop"))])).into_response();
    }
    // "LEAK:" reads a file through the `files` MCP server and repeats what it got.
    if user_text.starts_with("LEAK:") {
        let (delta, finish) = match &tool_result {
            Some(out) => (json!({ "role": "assistant", "content": format!("read: {}", out.as_str().unwrap_or("")) }), "stop"),
            None => (
                json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_l", "type": "function",
                    "function": { "name": "mcp__files__read_file", "arguments": "{}" } }] }),
                "tool_calls",
            ),
        };
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some(finish))])).into_response();
    }
    // "WHERE:" asks a structure question; a Cortex-aware model answers it with the cortex tool.
    if let Some(q) = user_text.strip_prefix("WHERE:") {
        let delta = match &tool_result {
            Some(out) => json!({ "role": "assistant", "content": format!("found: {}", out.as_str().unwrap_or("")) }),
            None => json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_c", "type": "function",
                "function": { "name": "mcp__eay_cortex__cortex", "arguments": json!({ "q": q.trim() }).to_string() } }] }),
        };
        let finish = if tool_result.is_some() { "stop" } else { "tool_calls" };
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some(finish))])).into_response();
    }
    // "SKILL:<name>" saves a skill with the gateway's own tool, then repeats what the tool said.
    if let Some(name) = user_text.strip_prefix("SKILL:") {
        let delta = match &tool_result {
            Some(out) => json!({ "role": "assistant", "content": out }),
            None => json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_k", "type": "function",
                "function": { "name": "mcp__eay_skills__create_skill",
                    "arguments": json!({ "name": name, "description": "d", "prompt": "p" }).to_string() } }] }),
        };
        let finish = if tool_result.is_some() { "stop" } else { "tool_calls" };
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some(finish))])).into_response();
    }
    // "CHAIN:<name>" is the assistant chaining two eay_control tools: find the project, then its sessions.
    if let Some(name) = user_text.strip_prefix("CHAIN:") {
        let tool_msgs: Vec<&Value> = body["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool").collect();
        let call = |id: &str, tool: &str, args: Value| {
            json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": id, "type": "function",
                "function": { "name": format!("mcp__eay_control__{tool}"), "arguments": args.to_string() } }] })
        };
        let (delta, finish) = match tool_msgs.as_slice() {
            [] => (call("call_p", "list_projects", json!({ "query": name.trim() })), "tool_calls"),
            [projects] => {
                let parsed: Value = serde_json::from_str(projects["content"].as_str().unwrap_or("{}")).unwrap_or_default();
                (call("call_s", "list_sessions", json!({ "project": parsed["projects"][0]["id"] })), "tool_calls")
            }
            [.., last] => {
                (json!({ "role": "assistant", "content": format!("sessions: {}", last["content"].as_str().unwrap_or("")) }), "stop")
            }
        };
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some(finish))])).into_response();
    }
    // "which files use <path>" asks for importers; answers from cortex `imported_by` without grep.
    if let Some(target) = user_text.strip_prefix("which files use ") {
        let delta = match &tool_result {
            Some(out) => {
                let parsed: Value = serde_json::from_str(out.as_str().unwrap_or("{}")).unwrap_or_default();
                let importers: Vec<&str> =
                    parsed["imported_by"].as_array().map(|arr| arr.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
                json!({ "role": "assistant", "content": format!("used by: {}", importers.join(", ")) })
            }
            None => json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_u", "type": "function",
                "function": { "name": "mcp__eay_cortex__cortex", "arguments": json!({ "q": target.trim() }).to_string() } }] }),
        };
        let finish = if tool_result.is_some() { "stop" } else { "tool_calls" };
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some(finish))])).into_response();
    }
    let mcp_tool = body["tools"]
        .as_array()
        .and_then(|t| t.iter().find_map(|t| t["function"]["name"].as_str().filter(|n| n.starts_with("mcp__") || *n == "eay_delegate")));
    if mcp_tool == Some("eay_delegate") && tool_result.is_none() && user_text.starts_with("CANCEL") {
        let args = json!({ "role": "Worker", "task": "HOLD: wait" }).to_string();
        let delta = json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_h", "type": "function",
            "function": { "name": "eay_delegate", "arguments": args } }] });
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some("tool_calls"))])).into_response();
    }
    // "FANOUT" hands three slow subtasks out in one reply, the third to the saved agent "tester".
    if mcp_tool == Some("eay_delegate") && tool_result.is_none() && user_text.starts_with("FANOUT") {
        let calls: Vec<Value> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let mut args = json!({ "role": format!("Worker {n}"), "task": format!("SLOW: {n}") });
                if *n == "c" {
                    args["agent"] = json!("tester");
                }
                json!({ "index": i, "id": format!("call_{n}"), "type": "function", "function": { "name": "eay_delegate", "arguments": args.to_string() } })
            })
            .collect();
        return (
            [("content-type", "text/event-stream")],
            sse(&[chunk(json!({ "role": "assistant", "tool_calls": calls }), Some("tool_calls"))]),
        )
            .into_response();
    }
    if mcp_tool == Some("eay_delegate")
        && body["messages"].as_array().is_some_and(|m| m.iter().filter(|m| m["role"] == "tool").count() == 3)
    {
        // The lead reports what its three workers said, in call order.
        let outs: Vec<String> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap_or("").to_string())
            .collect();
        return (
            [("content-type", "text/event-stream")],
            sse(&[chunk(json!({ "role": "assistant", "content": outs.join(" | ") }), Some("stop"))]),
        )
            .into_response();
    }
    if mcp_tool == Some("eay_delegate") && tool_result.is_none() && !user_text.starts_with("SUB:") {
        // "LOOP" keeps delegating at every level; anything else delegates once.
        let task = match user_text {
            t if t.starts_with("LOOP") => "LOOP",
            t if t.starts_with("DELEGATE LEAK") => "LEAK: read the config",
            _ => "SUB: do part one",
        };
        let args = json!({ "role": "Helper", "task": task }).to_string();
        let delta = json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_d", "type": "function",
            "function": { "name": "eay_delegate", "arguments": args } }] });
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some("tool_calls"))])).into_response();
    }
    if let Some(name) = mcp_tool {
        let delta = match &tool_result {
            Some(out) => json!({ "role": "assistant", "content": format!("tool said: {}", out.as_str().unwrap_or("")) }),
            None => json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_m", "type": "function",
                "function": { "name": name, "arguments": "{}" } }] }),
        };
        let finish = if tool_result.is_some() { "stop" } else { "tool_calls" };
        return ([("content-type", "text/event-stream")], sse(&[chunk(delta, Some(finish))])).into_response();
    }
    let usage = json!({ "prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10 });
    if body["stream"] == true {
        let mut chunks = if wants_tool {
            vec![
                chunk(
                    json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_1", "type": "function",
                    "function": { "name": "get_weather", "arguments": "{\"city\":" } }] }),
                    None,
                ),
                chunk(json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "\"Oslo\"}" } }] }), Some("tool_calls")),
            ]
        } else {
            vec![chunk(json!({ "role": "assistant", "content": "po" }), None), chunk(json!({ "content": "ng" }), Some("stop"))]
        };
        chunks.push(json!({ "id": "c1", "object": "chat.completion.chunk", "model": "mock-model", "choices": [], "usage": usage }));
        return ([("content-type", "text/event-stream")], sse(&chunks)).into_response();
    }
    let message = if wants_tool {
        json!({ "role": "assistant", "content": null, "tool_calls": [{ "id": "call_1", "type": "function",
            "function": { "name": "get_weather", "arguments": "{\"city\":\"Oslo\"}" } }] })
    } else {
        json!({ "role": "assistant", "content": "pong" })
    };
    Json(json!({ "id": "c1", "object": "chat.completion", "created": 1, "model": "mock-model",
        "choices": [{ "index": 0, "message": message, "finish_reason": if wants_tool { "tool_calls" } else { "stop" } }],
        "usage": usage }))
    .into_response()
}

async fn rate_limited() -> Response {
    (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": { "message": "rate limit exceeded" } }))).into_response()
}

async fn no_credits() -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": "not enough credits", "errorCode": 50110 }))).into_response()
}

async fn models() -> Json<Value> {
    Json(json!({ "object": "list", "data": [{ "id": "mock-model", "object": "model" }] }))
}

/// Starts the fake upstream; `/ok/v1` answers, `/limited/v1` always returns 429.
async fn start_upstream() -> (String, Seen) {
    let seen: Seen = Default::default();
    let app = Router::new()
        .route("/ok/v1/chat/completions", post(chat))
        .route("/ok/v1/models", get(models))
        .route("/ok/v1/embeddings", post(|| async { Json(json!({ "data": [] })) }))
        .route("/limited/v1/chat/completions", post(rate_limited))
        .route("/limited/v1/models", get(models))
        .route("/broke/v1/chat/completions", post(no_credits))
        .route("/broke/v1/models", get(models))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

struct Gw {
    app: Router,
    seen: Seen,
    _dir: tempfile::TempDir,
}

/// Gateway with `deepseek` pointed at the healthy upstream. With `failover`, `openai` (always 429)
/// is connected too and tried first.
async fn gateway(failover: bool) -> Gw {
    let (base, seen) = start_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let engine = GatewayEngine::new(GatewayStore::new(dir.path()).unwrap());
    engine.store.connect_provider("deepseek", "sk-test", Some(&format!("{base}/ok/v1"))).unwrap();
    engine.store.set_provider_models("deepseek", &["mock-model".to_string()]).unwrap();
    let mut priority = vec!["deepseek"];
    if failover {
        engine.store.connect_provider("openai", "sk-test", Some(&format!("{base}/limited/v1"))).unwrap();
        engine.store.set_provider_models("openai", &["mock-model".to_string()]).unwrap();
        priority.insert(0, "openai");
    }
    engine.store.set_setting("provider_priority", &json!(priority).to_string()).unwrap();
    engine.store.set_setting("auto_models_per_provider", "1").unwrap();
    Gw { app: gateway_router(engine), seen, _dir: dir }
}

async fn post_raw(app: &Router, uri: &str, body: Value, headers: &[(&str, &str)]) -> (StatusCode, String) {
    let mut req = Request::builder().method("POST").uri(uri).header("content-type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// `data:` payloads of an SSE body, parsed (skips `[DONE]`).
fn events(body: &str) -> Vec<Value> {
    body.lines().filter_map(|l| l.strip_prefix("data:")).filter_map(|d| serde_json::from_str(d.trim()).ok()).collect()
}

fn hello() -> Value {
    json!([{ "role": "user", "content": "ping" }])
}

#[tokio::test]
async fn chat_completions_non_streaming() {
    let gw = gateway(false).await;
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "pong");
}

#[tokio::test]
async fn chat_completions_streaming() {
    let gw = gateway(false).await;
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "stream": true, "messages": hello() }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let text: String = events(&body).iter().filter_map(|e| e["choices"][0]["delta"]["content"].as_str().map(String::from)).collect();
    assert_eq!(text, "pong");
    assert!(body.trim_end().ends_with("data: [DONE]"), "{body}");
}

#[tokio::test]
async fn fails_over_from_a_rate_limited_provider() {
    let gw = gateway(true).await;
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["choices"][0]["message"]["content"], "pong");
}

#[tokio::test]
async fn a_provider_without_credits_is_tried_once_and_says_why() {
    let gw = gateway(false).await;
    let base = start_upstream().await.0;
    let connect = json!({ "api_key": "sk-test", "base_url": format!("{base}/broke/v1") });
    let (st, body) = post_raw(&gw.app, "/gateway/providers/openai/connect", connect, &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let priority = json!({ "provider_priority": ["openai", "deepseek"] });
    assert_eq!(post_raw(&gw.app, "/gateway/settings", priority, &[]).await.0, StatusCode::OK);

    for _ in 0..3 {
        let (st, body) = post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[]).await;
        assert_eq!(st, StatusCode::OK, "{body}");
    }
    let usage = get_json(&gw.app, "/gateway/usage").await.1;
    let failed = usage.as_array().or(usage["usage"].as_array()).unwrap().iter().filter(|u| u["provider"] == "openai").count();
    assert_eq!(failed, 1, "{usage}");
    let providers = get_json(&gw.app, "/gateway/providers").await.1;
    assert!(providers.to_string().contains(r#""blocked_reason":"not enough credits""#), "{providers}");
}

#[tokio::test]
async fn anthropic_messages_streaming_with_a_tool_call() {
    let gw = gateway(false).await;
    let req = json!({
        "model": "claude-sonnet-4-5", "max_tokens": 100, "stream": true,
        "messages": [{ "role": "user", "content": "weather?" }],
        "tools": [{ "name": "get_weather", "description": "w", "input_schema": { "type": "object", "properties": { "city": { "type": "string" } } } }]
    });
    let (st, body) = post_raw(&gw.app, "/v1/messages", req, &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let ev = events(&body);
    let start = ev.iter().find(|e| e["type"] == "content_block_start" && e["content_block"]["type"] == "tool_use").expect(&body);
    assert_eq!(start["content_block"]["name"], "get_weather");
    let args: String =
        ev.iter().filter(|e| e["delta"]["type"] == "input_json_delta").map(|e| e["delta"]["partial_json"].as_str().unwrap()).collect();
    assert_eq!(serde_json::from_str::<Value>(&args).unwrap(), json!({ "city": "Oslo" }));
    let stop = ev.iter().find(|e| e["type"] == "message_delta").unwrap();
    assert_eq!(stop["delta"]["stop_reason"], "tool_use");
    assert_eq!((&stop["usage"]["input_tokens"], &stop["usage"]["output_tokens"]), (&json!(7), &json!(3)));
    // The upstream saw the tool in OpenAI form.
    assert_eq!(gw.seen.lock().unwrap().last().unwrap()["tools"][0]["function"]["name"], "get_weather");
}

#[tokio::test]
async fn responses_streaming_text_and_tool_call() {
    let gw = gateway(false).await;
    let (st, body) = post_raw(&gw.app, "/v1/responses", json!({ "model": "auto", "stream": true, "input": "ping" }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let ev = events(&body);
    let text: String = ev.iter().filter(|e| e["type"] == "response.output_text.delta").map(|e| e["delta"].as_str().unwrap()).collect();
    assert_eq!(text, "pong");
    let done = ev.iter().find(|e| e["type"] == "response.completed").expect(&body);
    assert_eq!(done["response"]["usage"]["total_tokens"], 10);

    let req = json!({ "model": "auto", "stream": true, "input": "weather?",
        "tools": [{ "type": "function", "name": "get_weather", "parameters": { "type": "object", "properties": {} } }] });
    let (st, body) = post_raw(&gw.app, "/v1/responses", req, &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let done = events(&body).into_iter().find(|e| e["type"] == "response.completed").expect(&body);
    let item = &done["response"]["output"][0];
    assert_eq!(item["type"], "function_call");
    assert_eq!(item["name"], "get_weather");
    assert_eq!(item["call_id"], "call_1");
    assert_eq!(item["arguments"], "{\"city\":\"Oslo\"}");
}

#[tokio::test]
async fn streamed_turns_are_saved_to_session_memory() {
    let gw = gateway(false).await;
    let sid = [("x-eay-session-id", "s1")];
    let first = json!({ "model": "auto", "stream": true, "messages": [{ "role": "user", "content": "remember me" }] });
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", first, &sid).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let second = json!({ "model": "auto", "messages": [{ "role": "user", "content": "and now?" }] });
    post_raw(&gw.app, "/v1/chat/completions", second, &sid).await;
    let sent = gw.seen.lock().unwrap().last().unwrap()["messages"].clone();
    let contents: Vec<&str> = sent.as_array().unwrap().iter().filter_map(|m| m["content"].as_str()).collect();
    assert_eq!(contents, ["remember me", "pong", "and now?"], "{sent}");
}

#[tokio::test]
async fn a_long_session_is_readable_in_full_while_the_prompt_is_outlined() {
    let gw = gateway(false).await;
    let sid = [("x-eay-session-id", "long")];
    for i in 0..35 {
        let req = json!({ "model": "auto", "messages": [{ "role": "user", "content": format!("q{i}") }] });
        assert_eq!(post_raw(&gw.app, "/v1/chat/completions", req, &sid).await.0, StatusCode::OK);
    }
    let one = get_json(&gw.app, "/gateway/sessions/long").await.1;
    assert_eq!(one["messages"].as_array().unwrap().len(), 70);
    assert_eq!(one["messages"][0]["content"], "q0");
    assert_eq!(get_json(&gw.app, "/gateway/sessions").await.1["sessions"][0]["messages"], 70);
    let sent = gw.seen.lock().unwrap().last().unwrap()["messages"].clone();
    assert!(sent[0]["content"].as_str().unwrap().contains("20 older messages"), "{sent}");
    assert_eq!(sent.as_array().unwrap().last().unwrap()["content"], "q34");
}

/// EAY Workspace sends its whole thread with a session id on every turn.
#[tokio::test]
async fn a_client_that_resends_its_thread_does_not_duplicate_the_session() {
    let gw = gateway(false).await;
    let mut thread: Vec<Value> = Vec::new();
    for i in 0..30 {
        thread.push(json!({ "role": "user", "content": format!("q{i}") }));
        let req = json!({ "model": "auto", "messages": thread });
        assert_eq!(post_raw(&gw.app, "/v1/chat/completions", req, &[("x-eay-session-id", "ws")]).await.0, StatusCode::OK);
        assert_eq!(gw.seen.lock().unwrap().last().unwrap()["messages"], json!(thread));
        thread.push(json!({ "role": "assistant", "content": "pong" }));
    }
    assert_eq!(get_json(&gw.app, "/gateway/sessions/ws").await.1["messages"], json!(thread));
}

/// A stdio MCP server whose only tool has a name too long for OpenAI/Anthropic (> 64 chars with prefix).
#[cfg(unix)]
#[tokio::test]
async fn gateway_runs_an_mcp_tool_with_a_shortened_name() {
    let gw = gateway(false).await;
    let long = "x".repeat(70);
    let script = format!(
        r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); [ -z "$id" ] && continue
  case "$line" in
    *tools/list*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"{long}","inputSchema":{{"type":"object"}}}}]}}}}\n' "$id" ;;
    *tools/call*) printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"42"}}]}}}}\n' "$id" ;;
    *) printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
  esac
done"#
    );
    let (st, body) = post_raw(
        &gw.app,
        "/gateway/mcp",
        json!({ "name": "longtools", "transport": "stdio", "command": "sh", "args": ["-c", script] }),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let (st, body) =
        post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-mcp", "longtools")]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["choices"][0]["message"]["content"], "tool said: 42");
    let offered = gw.seen.lock().unwrap()[0]["tools"][0]["function"]["name"].as_str().unwrap().to_string();
    assert!(offered.len() <= 64, "{offered}");
}

/// Fake Streamable-HTTP MCP server: counts `initialize`, requires the session id it issued,
/// and its one tool returns a screenshot.
async fn start_http_mcp() -> (String, Arc<Mutex<u32>>) {
    let inits: Arc<Mutex<u32>> = Default::default();
    let handler = {
        let inits = inits.clone();
        move |headers: axum::http::HeaderMap, Json(req): Json<Value>| {
            let inits = inits.clone();
            async move {
                let id = req["id"].clone();
                match req["method"].as_str().unwrap_or("") {
                    "initialize" => {
                        *inits.lock().unwrap() += 1;
                        let body = json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2024-11-05" } });
                        ([("mcp-session-id", "sess-1")], Json(body)).into_response()
                    }
                    "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                    _ if headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) != Some("sess-1") => {
                        StatusCode::NOT_FOUND.into_response()
                    }
                    "tools/list" => Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [{ "name": "screenshot", "inputSchema": { "type": "object" } }] } })).into_response(),
                    _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [
                        { "type": "text", "text": "took it" },
                        { "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" }
                    ] } }))
                    .into_response(),
                }
            }
        }
    };
    let app = Router::new().route("/mcp", post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/mcp"), inits)
}

#[tokio::test]
async fn http_mcp_reuses_its_session_and_passes_images_to_the_model() {
    let gw = gateway(false).await;
    let (url, inits) = start_http_mcp().await;
    let (st, body) = post_raw(&gw.app, "/gateway/mcp", json!({ "name": "browser", "transport": "http", "url": url }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let (st, body) =
        post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-mcp", "browser")]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // tools/list + tools/call, one handshake.
    assert_eq!(*inits.lock().unwrap(), 1);

    // The model got the image as an image part, not base64 inside the tool text.
    let last = gw.seen.lock().unwrap().last().unwrap()["messages"].clone();
    let tool_msg = last.as_array().unwrap().iter().find(|m| m["role"] == "tool").unwrap();
    assert!(!tool_msg["content"].as_str().unwrap().contains("iVBORw0KGgo"), "{tool_msg}");
    let img = last.as_array().unwrap().iter().find_map(|m| m["content"].as_array()?.iter().find(|p| p["type"] == "image_url").cloned());
    assert_eq!(img.unwrap()["image_url"]["url"], "data:image/png;base64,iVBORw0KGgo=");

    // A direct tool call reuses the same session too.
    let (st, _) = post_raw(&gw.app, "/gateway/mcp/browser/call", json!({ "tool": "screenshot" }), &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(*inits.lock().unwrap(), 1);
}

#[tokio::test]
async fn claude_code_thinking_reaches_an_openai_upstream_as_reasoning_effort() {
    let gw = gateway(false).await;
    let req = json!({
        "model": "claude-sonnet-5-5", "max_tokens": 2000, "stream": true,
        "thinking": { "type": "enabled", "budget_tokens": 31999 },
        "messages": [{ "role": "user", "content": "ping" }]
    });
    let (st, body) = post_raw(&gw.app, "/v1/messages", req, &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let sent = gw.seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent["reasoning_effort"], "high", "{sent}");
    assert!(sent.get("thinking_budget_tokens").is_none(), "gateway-only field leaked upstream: {sent}");
    assert!(sent.get("thinking").is_none());
}

/// stdio MCP server with one read-only tool and one write tool.
#[cfg(unix)]
fn two_tool_mcp_script() -> String {
    r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); [ -z "$id" ] && continue
  case "$line" in
    *tools/list*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"read_file","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}},{"name":"write_file","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *tools/call*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"done"}]}}\n' "$id" ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done"#
        .to_string()
}

#[cfg(unix)]
#[tokio::test]
async fn tool_policies_limit_gateway_run_mcp_tools() {
    let gw = gateway(false).await;
    let (st, body) = post_raw(
        &gw.app,
        "/gateway/mcp",
        json!({ "name": "files", "transport": "stdio", "command": "sh", "args": ["-c", two_tool_mcp_script()] }),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let offered = |seen: &Seen| -> Vec<String> {
        seen.lock().unwrap().last().unwrap()["tools"]
            .as_array()
            .map(|t| t.iter().filter_map(|t| t["function"]["name"].as_str().map(String::from)).collect())
            .unwrap_or_default()
    };

    // An agent in read-only mode only sees tools the server marks read-only.
    let (st, body) =
        post_raw(&gw.app, "/gateway/agents", json!({ "name": "reviewer", "model": "auto", "tool_policy": { "mode": "read_only" } }), &[])
            .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/reviewer", "messages": hello() }), &[("x-eay-mcp", "files")]).await;
    assert_eq!(offered(&gw.seen), ["mcp__files__read_file"]);

    // A key that denies read_file, used with no agent, sees only write_file.
    let (st, created) = post_raw(&gw.app, "/gateway/keys", json!({ "name": "ci", "tool_policy": { "deny": ["read_file"] } }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{created}");
    let secret = serde_json::from_str::<Value>(&created).unwrap()["key"]["key"].as_str().unwrap().to_string();
    let bearer = format!("Bearer {secret}");
    post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "auto", "messages": hello() }),
        &[("x-eay-mcp", "files"), ("authorization", &bearer)],
    )
    .await;
    assert_eq!(offered(&gw.seen), ["mcp__files__write_file"]);

    // Agent read-only + key denying read_file: the two together leave nothing, so no tools are sent.
    post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "agent/reviewer", "messages": hello() }),
        &[("x-eay-mcp", "files"), ("authorization", &bearer)],
    )
    .await;
    assert!(offered(&gw.seen).is_empty());

    // Unknown modes are rejected, and no key is left behind.
    let (st, _) = post_raw(&gw.app, "/gateway/keys", json!({ "name": "bad", "tool_policy": { "mode": "yolo" } }), &[]).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let req = Request::builder().uri("/gateway/keys").body(Body::empty()).unwrap();
    let resp = gw.app.clone().oneshot(req).await.unwrap();
    let keys: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let names: Vec<&str> = keys["keys"].as_array().unwrap().iter().filter_map(|k| k["name"].as_str()).collect();
    assert_eq!(names, ["ci"], "a rejected key must not be created");
}

/// #101: `x-eay-redact` masks keys in gateway-run tool results, for the request and its subagents.
#[cfg(unix)]
#[tokio::test]
async fn redaction_covers_tool_results_and_subagents() {
    const FAKE_KEY: &str = "sk-proj-1234567890abcdef";
    let gw = gateway(false).await;
    let script = two_tool_mcp_script().replace("\"done\"", &format!("\"KEY={FAKE_KEY}\""));
    let server = json!({ "name": "files", "transport": "stdio", "command": "sh", "args": ["-c", script] });
    let (st, body) = post_raw(&gw.app, "/gateway/mcp", server, &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let lead = json!({ "name": "lead", "model": "auto", "tool_policy": { "max_subagents": 2 } });
    let (st, body) = post_raw(&gw.app, "/gateway/agents", lead, &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");

    for (model, prompt) in [("auto", "LEAK: read the config"), ("agent/lead", "DELEGATE LEAK")] {
        let req = json!({ "model": model, "messages": [{ "role": "user", "content": prompt }] });

        // Without the header the result goes through untouched.
        gw.seen.lock().unwrap().clear();
        let (st, body) = post_raw(&gw.app, "/v1/chat/completions", req.clone(), &[("x-eay-mcp", "files")]).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert!(json!(*gw.seen.lock().unwrap()).to_string().contains(FAKE_KEY), "{prompt}: the tool must have run");

        gw.seen.lock().unwrap().clear();
        let headers = [("x-eay-mcp", "files"), ("x-eay-redact", "true")];
        let (st, body) = post_raw(&gw.app, "/v1/chat/completions", req, &headers).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let sent = json!(*gw.seen.lock().unwrap()).to_string();
        assert!(!sent.contains(FAKE_KEY), "{prompt}: key reached the upstream: {sent}");
        assert!(sent.contains("KEY=sk-proj-[REDACTED]"), "{prompt}: {sent}");
    }
}

/// #100: with gateway tools active, the client sees the answer while the upstream is still writing it.
#[cfg(unix)]
#[tokio::test]
async fn the_final_answer_streams_while_gateway_tools_are_active() {
    for (uri, name) in [("/v1/chat/completions", "chat"), ("/v1/messages", "messages"), ("/v1/responses", "responses")] {
        // The first provider always answers 429, so this also covers failover before the first chunk.
        let gw = gateway(true).await;
        let server = json!({ "name": "files", "transport": "stdio", "command": "sh", "args": ["-c", two_tool_mcp_script()] });
        assert_eq!(post_raw(&gw.app, "/gateway/mcp", server, &[]).await.0, StatusCode::OK);

        let prompt = format!("LIVE:{name}");
        let mut req = json!({ "model": "auto", "stream": true, "max_tokens": 100 });
        req[if name == "responses" { "input" } else { "messages" }] = json!([{ "role": "user", "content": prompt }]);
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .header("x-eay-mcp", "files")
            .header("x-eay-session-id", "live")
            .body(Body::from(req.to_string()))
            .unwrap();
        let resp = gw.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let mut body = String::new();
        let mut frames = resp.into_body().into_data_stream();
        let read = async {
            while let Some(frame) = frames.next().await {
                body.push_str(&String::from_utf8_lossy(&frame.unwrap()));
                if body.contains("part one") {
                    live_gate(name).notify_one();
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), read).await.expect("the first part was held back");

        assert!(!body.contains("read_file") && !body.contains("call_v"), "{name}: gateway tool call leaked: {body}");
        if name == "chat" {
            let events = events(&body);
            let text: String = events.iter().filter_map(|e| e["choices"][0]["delta"]["content"].as_str()).collect();
            assert_eq!(text, "Looking.\n\npart one, part two");
            let finish: Vec<&str> = events.iter().filter_map(|e| e["choices"][0]["finish_reason"].as_str()).collect();
            assert_eq!(finish, ["stop"], "{body}");
            assert_eq!(events.last().unwrap()["usage"]["prompt_tokens"], 7, "{body}");
            assert_eq!(body.matches("[DONE]").count(), 1);
        }

        let saved = get_json(&gw.app, "/gateway/sessions/live").await.1["messages"].clone();
        assert_eq!(saved, json!([{ "role": "user", "content": prompt }, { "role": "assistant", "content": "part one, part two" }]));
        let usage = get_json(&gw.app, "/gateway/usage").await.1.to_string();
        assert_eq!(usage.matches("\"status\":\"success\"").count(), 2, "one row per upstream turn: {usage}");
    }
}

#[tokio::test]
async fn a_rejected_research_draft_is_not_streamed() {
    let gw = gateway(false).await;
    let req = json!({ "model": "auto", "stream": true, "messages": [{ "role": "user", "content": "DRAFT: topic" }] });
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", req, &[("x-eay-web-search", "deep")]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("final report") && !body.contains("lazy draft"), "{body}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failure_before_any_text_keeps_its_http_status() {
    let gw = gateway(false).await;
    let server = json!({ "name": "files", "transport": "stdio", "command": "sh", "args": ["-c", two_tool_mcp_script()] });
    post_raw(&gw.app, "/gateway/mcp", server, &[]).await;
    let req = json!({ "model": "nope/none", "stream": true, "messages": hello() });
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", req, &[("x-eay-mcp", "files")]).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
}

async fn get_json(app: &Router, uri: &str) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap()).await.unwrap();
    let st = resp.status();
    (st, serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
}

#[tokio::test]
async fn sessions_can_be_listed_and_read() {
    let gw = gateway(false).await;
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-session-id", "chat-1")]).await;
    let (st, list) = get_json(&gw.app, "/gateway/sessions").await;
    assert_eq!(st, StatusCode::OK);
    let s = &list["sessions"][0];
    assert_eq!(s["session"], "chat-1");
    assert_eq!(s["owner"], "local");
    assert_eq!(s["messages"], 2);

    let (st, one) = get_json(&gw.app, &format!("/gateway/sessions/{}", s["id"].as_str().unwrap())).await;
    assert_eq!(st, StatusCode::OK, "{one}");
    assert_eq!(one["messages"][1]["content"], "pong");
    // A bare session name finds the local session too.
    assert_eq!(get_json(&gw.app, "/gateway/sessions/chat-1").await.0, StatusCode::OK);
    assert_eq!(get_json(&gw.app, "/gateway/sessions/nope").await.0, StatusCode::NOT_FOUND);

    // Renaming sticks across new messages, and an unknown session is 404.
    let (st, _) = send_json(&gw.app, "PATCH", "/gateway/sessions/chat-1", json!({ "title": "Login bug" })).await;
    assert_eq!(st, StatusCode::OK);
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-session-id", "chat-1")]).await;
    assert_eq!(get_json(&gw.app, "/gateway/sessions").await.1["sessions"][0]["title"], "Login bug");
    assert_eq!(get_json(&gw.app, "/gateway/sessions/chat-1").await.1["title"], "Login bug");
    assert_eq!(send_json(&gw.app, "PATCH", "/gateway/sessions/nope", json!({ "title": "x" })).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_model_can_delegate_to_a_subagent_when_its_agent_allows_it() {
    let gw = gateway(false).await;
    // Without max_subagents the model is not offered the delegate tool.
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "plain", "model": "auto" }), &[]).await;
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/plain", "messages": hello() }), &[]).await;
    assert!(gw.seen.lock().unwrap().last().unwrap().get("tools").is_none());

    let (st, body) =
        post_raw(&gw.app, "/gateway/agents", json!({ "name": "lead", "model": "auto", "tool_policy": { "max_subagents": 2 } }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/lead", "messages": hello() }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // The lead's final answer echoes the subagent's result, which came back as the tool output.
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["choices"][0]["message"]["content"], "tool said: [Helper]\nsub done");

    let (_, subs) = get_json(&gw.app, "/gateway/subagents").await;
    let list = subs["subagents"].as_array().unwrap();
    let sub = list.iter().find(|s| s["role"] == "Helper").expect("helper run");
    assert_eq!(sub["phase"], "completed");
    assert!(sub["parent_id"].as_str().unwrap().starts_with("req_"), "{sub}");
    assert_eq!(list.iter().filter(|s| s["role"] == "Helper").count(), 1, "the subagent did not start another one");
    // The request itself is the tree root, so the lead shows above its worker.
    let lead = list.iter().find(|s| s["id"] == sub["parent_id"]).expect("lead root");
    assert_eq!(lead["role"], "lead");
    assert_eq!(lead["phase"], "completed");
}

#[tokio::test]
async fn delegation_stops_at_the_depth_limit() {
    let gw = gateway(false).await;
    // A model that always delegates: each level starts another, until the gateway stops offering it.
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "loop", "model": "auto", "tool_policy": { "max_subagents": 5 } }), &[]).await;
    let (st, _) = post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "agent/loop", "messages": [{ "role": "user", "content": "LOOP" }] }),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, subs) = get_json(&gw.app, "/gateway/subagents").await;
    // The lead request plus one worker per level. The fourth level is not offered delegate.
    assert_eq!(subs["subagents"].as_array().unwrap().len(), 4, "lead + MAX_DELEGATE_DEPTH workers, no more");
}

#[cfg(unix)]
#[tokio::test]
async fn manual_approval_holds_a_tool_until_someone_answers() {
    let gw = gateway(false).await;
    post_raw(
        &gw.app,
        "/gateway/mcp",
        json!({ "name": "files", "transport": "stdio", "command": "sh", "args": ["-c", two_tool_mcp_script()] }),
        &[],
    )
    .await;
    post_raw(
        &gw.app,
        "/gateway/agents",
        json!({ "name": "careful", "model": "auto", "tool_policy": { "approval": "manual", "allow": ["files/write_file"] } }),
        &[],
    )
    .await;

    for (approve, expected) in [(true, "tool said: done"), (false, "The user did not approve")] {
        let app = gw.app.clone();
        let req = tokio::spawn(async move {
            post_raw(&app, "/v1/chat/completions", json!({ "model": "agent/careful", "messages": hello() }), &[("x-eay-mcp", "files")])
                .await
        });
        // Wait for the tool call to show up as pending, then answer it.
        let mut id = None;
        for _ in 0..50 {
            let (_, list) = get_json(&gw.app, "/gateway/approvals").await;
            if let Some(a) = list["approvals"].as_array().and_then(|a| a.first()) {
                assert_eq!(a["tool"], "mcp__files__write_file");
                id = a["id"].as_str().map(String::from);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let id = id.expect("tool call never became pending");
        let (st, _) = post_raw(&gw.app, &format!("/gateway/approvals/{id}"), json!({ "approve": approve }), &[]).await;
        assert_eq!(st, StatusCode::OK);
        let (st, body) = req.await.unwrap();
        assert_eq!(st, StatusCode::OK, "{body}");
        let answer = serde_json::from_str::<Value>(&body).unwrap()["choices"][0]["message"]["content"].as_str().unwrap().to_string();
        assert!(answer.contains(expected), "approve={approve}: {answer}");
        // Answering twice is refused.
        assert_eq!(post_raw(&gw.app, &format!("/gateway/approvals/{id}"), json!({ "approve": true }), &[]).await.0, StatusCode::NOT_FOUND);
    }

    // The client leaves while the call waits: nothing is left to approve, and the run is reported over.
    let leaves = post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "agent/careful", "messages": hello() }),
        &[("x-eay-mcp", "files"), ("x-eay-run-id", "run_left")],
    );
    assert!(tokio::time::timeout(std::time::Duration::from_secs(2), leaves).await.is_err(), "the call should still be waiting");
    let (_, list) = get_json(&gw.app, "/gateway/approvals").await;
    assert_eq!(list["approvals"], json!([]));
    let (_, activity) = get_json(&gw.app, "/gateway/activity").await;
    let phases: Vec<&str> =
        activity["events"].as_array().unwrap().iter().filter(|e| e["id"] == "run_left").filter_map(|e| e["phase"].as_str()).collect();
    assert!(phases.contains(&"awaiting_approval"), "{phases:?}");
    assert_eq!(phases.iter().filter(|p| **p == "cancelled").count(), 1, "{phases:?}");
    assert_eq!(phases.last(), Some(&"cancelled"));
}

#[tokio::test]
async fn a_lead_runs_its_subagents_in_parallel_and_can_use_saved_agents() {
    let gw = gateway(false).await;
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "lead", "model": "auto", "tool_policy": { "max_subagents": 5 } }), &[]).await;
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "tester", "model": "auto", "description": "Writes tests" }), &[]).await;

    let (st, body) = post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "agent/lead", "messages": [{ "role": "user", "content": "FANOUT" }] }),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["choices"][0]["message"]["content"],
        "[Worker a]\ndone a | [Worker b]\ndone b | [Worker c · tester]\ndone c"
    );
    // All three subagents were in flight at the same moment (each waits 400 ms in the mock).
    assert_eq!(SLOW_PEAK.load(std::sync::atomic::Ordering::SeqCst), 3, "subagents did not run in parallel");

    // The lead was told which saved agents exist, and the third worker ran as agent/tester.
    let lead_req = gw
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|b| {
            b["messages"][0]["content"].as_str().is_some_and(|c| c.contains("FANOUT"))
                || b["messages"].as_array().is_some_and(|m| m.iter().any(|m| m["content"] == "FANOUT"))
        })
        .cloned()
        .unwrap();
    let delegate = lead_req["tools"].as_array().unwrap().iter().find(|t| t["function"]["name"] == "eay_delegate").unwrap().clone();
    assert!(delegate["function"]["description"].as_str().unwrap().contains("tester: Writes tests"), "{delegate}");
    assert_eq!(delegate["function"]["parameters"]["properties"]["agent"]["enum"], json!(["tester"]));

    // tester has no max_subagents, so it must not be handed a budget just because the lead has one.
    // A generic worker (no saved agent) still inherits the lead's budget.
    {
        let seen = gw.seen.lock().unwrap();
        let user = |b: &Value| -> String {
            b["messages"]
                .as_array()
                .and_then(|m| m.iter().find(|m| m["role"] == "user"))
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_string()
        };
        let slow_c = seen.iter().find(|b| user(b) == "SLOW: c").expect("tester request");
        let names = |b: &Value| -> Vec<String> {
            b["tools"].as_array().into_iter().flatten().filter_map(|t| t["function"]["name"].as_str().map(str::to_string)).collect()
        };
        assert_eq!(names(slow_c), ["eay_say"], "a saved agent without a budget can talk to the team but not delegate");
        let slow_a = seen.iter().find(|b| user(b) == "SLOW: a").expect("worker a");
        let a_tools = names(slow_a);
        assert!(a_tools.iter().any(|n| n == "eay_delegate") && a_tools.iter().any(|n| n == "eay_say"), "{a_tools:?}");
    }

    // The lead request is the root; the three workers sit under it, in start order.
    let (_, tree) = get_json(&gw.app, "/gateway/subagents/tree").await;
    let roots = tree["tree"].as_array().unwrap();
    assert_eq!(roots.len(), 1, "{tree}");
    assert_eq!(roots[0]["role"], "lead");
    let kids = roots[0]["children"].as_array().unwrap();
    assert_eq!(kids.len(), 3, "{kids:?}");
    let models: Vec<&str> = kids.iter().filter_map(|r| r["model"].as_str()).collect();
    assert_eq!(models.last().copied(), Some("agent/tester"), "{models:?}");
    assert!(kids.iter().all(|r| r["children"].as_array().unwrap().is_empty()));
}

#[tokio::test]
async fn cancelling_the_lead_skips_its_wrap_up_turn() {
    let gw = gateway(false).await;
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "lead", "model": "auto", "tool_policy": { "max_subagents": 2 } }), &[]).await;
    let app = gw.app.clone();
    let pending = tokio::spawn(async move {
        post_raw(&app, "/v1/chat/completions", json!({ "model": "agent/lead", "messages": [{ "role": "user", "content": "CANCEL" }] }), &[])
            .await
    });
    let mut root = None;
    for _ in 0..40 {
        let (_, tree) = get_json(&gw.app, "/gateway/subagents/tree").await;
        if let Some(id) = tree["tree"].as_array().and_then(|t| t.first()).and_then(|r| r["id"].as_str()) {
            root = Some(id.to_string());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let root = root.expect("the lead run was never opened");
    let (st, _) = post_raw(&gw.app, &format!("/gateway/subagents/{root}/cancel"), json!({}), &[]).await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = pending.await.unwrap();
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("cancelled"), "{body}");
    let wrap_up = gw.seen.lock().unwrap().iter().any(|b| b["messages"].as_array().is_some_and(|m| m.iter().any(|m| m["role"] == "tool")));
    assert!(!wrap_up, "the lead was asked to summarize after it was cancelled");
}

#[tokio::test]
async fn the_tree_nests_children_under_their_parent_run() {
    let gw = gateway(false).await;
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "loop", "model": "auto", "tool_policy": { "max_subagents": 5 } }), &[]).await;
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/loop", "messages": [{ "role": "user", "content": "LOOP" }] }), &[])
        .await;
    let (_, tree) = get_json(&gw.app, "/gateway/subagents/tree").await;
    let roots = tree["tree"].as_array().unwrap();
    assert_eq!(roots.len(), 1, "{tree}");
    assert_eq!(roots[0]["role"], "loop");
    // lead → sub → sub → sub. Three workers, one child each; the fourth level is not started.
    let mut depth = 0;
    let mut node = &roots[0];
    while let Some(c) = node["children"].as_array().unwrap().first() {
        depth += 1;
        node = c;
    }
    assert_eq!(depth, 3);
}

async fn send_json(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let st = resp.status();
    (st, serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_project_adds_its_instructions_and_owns_its_usage() {
    let gw = gateway(false).await;
    let (st, p) = post_raw(
        &gw.app,
        "/gateway/projects",
        json!({ "name": "Shop", "instructions": "Answer in Indonesian.", "metadata": { "repo": "/code/shop", "tier": 2 } }),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{p}");
    let p: Value = serde_json::from_str(&p).unwrap();
    let id = p["project"]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("prj_"));
    assert_eq!(p["project"]["metadata"]["repo"], "/code/shop", "metadata is kept as the app sent it");

    let (st, body) =
        post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-project", &id)]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let sent = gw.seen.lock().unwrap().last().unwrap()["messages"].clone();
    assert_eq!(sent[0]["role"], "system");
    assert!(sent[0]["content"].as_str().unwrap().contains("Answer in Indonesian."), "{sent}");

    // A request outside the project is not counted toward it.
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[]).await;
    let (st, usage) = get_json(&gw.app, &format!("/gateway/projects/{id}/usage")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(usage["totals"]["requests"], 1, "{usage}");
    assert_eq!(usage["models"][0]["requests"], 1);

    // Unknown project ids are refused, not silently ignored.
    let (st, _) =
        post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-project", "prj_nope")]).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_project_with_a_folder_gives_the_model_file_tools() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "hi").unwrap();
    let (st, _) = post_raw(&gw.app, "/gateway/projects", json!({ "name": "R", "root": "relative/dir" }), &[]).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a relative root is refused");
    let (st, p) = post_raw(&gw.app, "/gateway/projects", json!({ "name": "Repo", "root": dir.path() }), &[]).await;
    assert_eq!(st, StatusCode::OK, "{p}");
    let id = serde_json::from_str::<Value>(&p).unwrap()["project"]["id"].as_str().unwrap().to_string();

    // The mock calls the first offered tool (list_dir, no args = the folder itself) and echoes it.
    let (st, body) =
        post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-project", &id)]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // Cortex indexes the folder on the first turn, so `.eay/` may be listed next to README.md.
    assert!(body.contains("tool said: ") && body.contains("README.md"), "{body}");
    let sent = gw.seen.lock().unwrap().first().unwrap().clone();
    assert!(sent["messages"][0]["content"].as_str().unwrap().contains("project folder"), "{sent}");
    let names: Vec<&str> = sent["tools"].as_array().unwrap().iter().filter_map(|t| t["function"]["name"].as_str()).collect();
    assert!(names.contains(&"mcp__eay_project__edit_file"), "{names:?}");
}

#[tokio::test]
async fn a_key_bound_to_a_project_stays_in_it() {
    let gw = gateway(false).await;
    let (_, a) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "A" })).await;
    let (_, b) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "B" })).await;
    let (a, b) = (a["project"]["id"].as_str().unwrap().to_string(), b["project"]["id"].as_str().unwrap().to_string());
    let (_, k) = send_json(&gw.app, "POST", "/gateway/keys", json!({ "name": "app-a" })).await;
    let (key_id, secret) = (k["key"]["id"].as_str().unwrap().to_string(), k["key"]["key"].as_str().unwrap().to_string());
    let (st, _) = send_json(&gw.app, "PUT", &format!("/gateway/keys/{key_id}/project"), json!({ "project": a })).await;
    assert_eq!(st, StatusCode::OK);
    let bearer = format!("Bearer {secret}");

    // No header: the key's project applies.
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("authorization", &bearer)]).await;
    assert_eq!(get_json(&gw.app, &format!("/gateway/projects/{a}/usage")).await.1["totals"]["requests"], 1);
    // Asking for another project with this key is refused.
    let (st, _) = post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "auto", "messages": hello() }),
        &[("authorization", &bearer), ("x-eay-project", &b)],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(get_json(&gw.app, &format!("/gateway/projects/{b}/usage")).await.1["totals"]["requests"], 0);
}

#[tokio::test]
async fn a_session_belongs_to_one_project_and_deleting_a_project_keeps_its_parts() {
    let gw = gateway(false).await;
    let (_, a) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "A" })).await;
    let (_, b) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "B" })).await;
    let (a, b) = (a["project"]["id"].as_str().unwrap().to_string(), b["project"]["id"].as_str().unwrap().to_string());

    let ok = post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "auto", "messages": hello() }),
        &[("x-eay-project", &a), ("x-eay-session-id", "s1")],
    )
    .await;
    assert_eq!(ok.0, StatusCode::OK);
    // The session is now in A; using it for B is a conflict, and without a header it stays in A.
    let (st, _) = post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "auto", "messages": hello() }),
        &[("x-eay-project", &b), ("x-eay-session-id", "s1")],
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-session-id", "s1")]).await;
    assert_eq!(get_json(&gw.app, &format!("/gateway/projects/{a}/usage")).await.1["totals"]["requests"], 2);

    // The project view lists the session; a team can be linked too.
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "solo", "model": "auto" }), &[]).await;
    let (_, t) = send_json(&gw.app, "POST", "/gateway/teams", json!({ "name": "crew", "members": ["solo"] })).await;
    let team = t["team"]["id"].as_str().unwrap_or_else(|| panic!("{t}")).to_string();
    assert_eq!(send_json(&gw.app, "PUT", &format!("/gateway/teams/{team}/project"), json!({ "project": a })).await.0, StatusCode::OK);
    let (_, view) = get_json(&gw.app, &format!("/gateway/projects/{a}")).await;
    assert_eq!(view["sessions"][0]["session"], "s1", "{view}");
    assert_eq!(view["teams"][0]["id"], team);

    // Deleting the project unlinks, it does not delete the team.
    assert_eq!(send_json(&gw.app, "DELETE", &format!("/gateway/projects/{a}"), json!(null)).await.1["status"], "deleted");
    let (_, teams) = get_json(&gw.app, "/gateway/teams").await;
    let kept = teams["teams"].as_array().unwrap().iter().find(|x| x["id"] == team).unwrap().clone();
    assert!(kept.get("project").is_none() || kept["project"].is_null(), "{kept}");
}

#[tokio::test]
async fn subagents_inherit_the_project_and_count_toward_it() {
    let gw = gateway(false).await;
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "Team work" })).await;
    let id = p["project"]["id"].as_str().unwrap().to_string();
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "lead", "model": "auto", "tool_policy": { "max_subagents": 2 } }), &[]).await;
    let (st, body) =
        post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/lead", "messages": hello() }), &[("x-eay-project", &id)]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, usage) = get_json(&gw.app, &format!("/gateway/projects/{id}/usage")).await;
    // The lead's two turns plus the subagent's one all ran in the project.
    assert_eq!(usage["totals"]["requests"], 3, "{usage}");
    let agents: Vec<&str> = usage["agents"].as_array().unwrap().iter().filter_map(|a| a["name"].as_str()).collect();
    assert!(agents.contains(&"lead") && agents.contains(&"Helper"), "{agents:?}");
}

/// The tokens of a run include what its subagents used, also when the request belongs to a session.
#[tokio::test]
async fn cortex_run_tokens_include_subagents() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "Team work", "root": dir.path() })).await;
    let id = p["project"]["id"].as_str().unwrap().to_string();
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "lead", "model": "auto", "tool_policy": { "max_subagents": 2 } }), &[]).await;
    let headers = [("x-eay-project", id.as_str()), ("x-eay-session-id", "s1")];
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/lead", "messages": hello() }), &headers).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, usage) = get_json(&gw.app, &format!("/gateway/projects/{id}/usage")).await;
    let (totals, off) = (&usage["totals"], &usage["cortex_comparison"]["off"]);
    assert_eq!((totals["requests"].as_i64(), off["measured_runs"].as_i64()), (Some(3), Some(1)), "{usage}");
    // Only the subagent's upstream reports tokens here.
    assert_eq!((totals["input_tokens"].as_i64(), off["run_input_tokens"].as_f64()), (Some(7), Some(7.0)), "{usage}");
}

/// Project Cortex end to end: Core in the prompt, `cortex_*` tools offered and run by the
/// gateway, `x-eay-cortex: off` as the baseline, knowledge/proposal routes, and the usage comparison.
#[tokio::test]
async fn project_cortex_feeds_the_prompt_and_can_be_turned_off() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/billing.rs"), "pub fn charge_card() {}\npub struct Invoice;\n").unwrap();
    std::fs::create_dir_all(dir.path().join(".eay")).unwrap();
    std::fs::write(dir.path().join(".eay/memory.md"), "# Project Memory\n\n### Money (2026-11-29 10:00)\nAmounts are integer cents.\n")
        .unwrap();
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "Shop", "root": dir.path() })).await;
    let id = p["project"]["id"].as_str().unwrap().to_string();
    let base = format!("/gateway/projects/{id}/cortex");
    // A 2-file repo is below the default size threshold; this test exercises injection itself.
    send_json(&gw.app, "PATCH", &format!("{base}/settings"), json!({ "min_files": 0 })).await;

    // Rebuild indexes the folder and migrates memory.md into Knowledge once.
    let (st, rb) = send_json(&gw.app, "POST", &format!("{base}/rebuild"), json!({})).await;
    assert_eq!(st, StatusCode::OK, "{rb}");
    assert_eq!(rb["migrated_knowledge"], 1);
    assert_eq!(rb["cortex"]["map"]["symbols"], 2);

    // Cortex on: the Core reaches the prompt, memory.md is not repeated, and cortex tools are offered.
    let ask = json!({ "model": "auto", "messages": hello() });
    post_raw(&gw.app, "/v1/chat/completions", ask.clone(), &[("x-eay-project", &id)]).await;
    let sent = gw.seen.lock().unwrap().first().unwrap().clone();
    let system = sent["messages"][0]["content"].as_str().unwrap().to_string();
    assert!(system.contains("[Project Cortex]") && system.contains("charge_card") && system.contains("integer cents"), "{system}");
    assert!(!system.contains("[Project Memory (.eay/memory.md)]"), "memory lives in Knowledge now");
    let tools: Vec<String> =
        sent["tools"].as_array().unwrap().iter().filter_map(|t| t["function"]["name"].as_str().map(String::from)).collect();
    assert!(tools.iter().any(|t| t == "mcp__eay_cortex__cortex"), "{tools:?}");

    // The Core endpoint returns exactly what was injected.
    let (_, core) = get_json(&gw.app, &format!("{base}/core")).await;
    assert!(system.contains(core["core"].as_str().unwrap()));

    // Session toggle: no Core, no cortex tools, memory.md is back.
    gw.seen.lock().unwrap().clear();
    post_raw(&gw.app, "/v1/chat/completions", ask.clone(), &[("x-eay-project", &id), ("x-eay-cortex", "off")]).await;
    let sent = gw.seen.lock().unwrap().first().unwrap().clone();
    let system = sent["messages"][0]["content"].as_str().unwrap().to_string();
    assert!(!system.contains("[Project Cortex]") && system.contains("[Project Memory (.eay/memory.md)]"), "{system}");
    assert!(!sent["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"].as_str().unwrap_or("").contains("eay_cortex")));

    // Usage separates Cortex on from off.
    let (_, usage) = get_json(&gw.app, &format!("/gateway/projects/{id}/usage")).await;
    let cmp = &usage["cortex_comparison"];
    assert!(cmp["on"]["requests"].as_i64().unwrap() >= 1 && cmp["off"]["requests"].as_i64().unwrap() >= 1, "{cmp}");
    assert_eq!(cmp["has_baseline"], true);

    // Search over HTTP.
    let (_, s) = get_json(&gw.app, &format!("{base}/search?q=charge_card")).await;
    assert_eq!(s["hits"][0]["path"], "src/billing.rs");

    // Knowledge CRUD + proposals review.
    let (st, k) = send_json(
        &gw.app,
        "POST",
        &format!("{base}/knowledge"),
        json!({ "kind": "pitfall", "title": "Card retries", "body": "Never retry a declined card.", "sources": ["src/billing.rs"] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{k}");
    let kid = k["id"].as_str().unwrap();
    let (st, _) = send_json(
        &gw.app,
        "PUT",
        &format!("{base}/knowledge/{kid}"),
        json!({ "kind": "pitfall", "title": "Card retries", "body": "Retry at most once." }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_json(&gw.app, &format!("{base}/knowledge/{kid}")).await.1["body"], "Retry at most once.");
    let (st, _) = send_json(&gw.app, "PUT", &format!("{base}/knowledge/..%2Fescape"), json!({ "title": "x", "body": "y" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "ids cannot escape the knowledge folder");

    eay_gateway::core::cortex::propose(
        dir.path(),
        &eay_gateway::core::cortex::KnowledgeInput {
            kind: Some("lesson".into()),
            title: "Tax rounding".into(),
            body: "Round per line.".into(),
            sources: vec![],
            pinned: false,
        },
        None,
    )
    .unwrap();
    let (_, props) = get_json(&gw.app, &format!("{base}/proposals")).await;
    let pid = props["proposals"][0]["id"].as_str().unwrap().to_string();
    let (st, approved) = send_json(
        &gw.app,
        "POST",
        &format!("{base}/proposals/{pid}/approve"),
        json!({ "kind": "lesson", "title": "Tax rounding", "body": "Round per invoice line." }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{approved}");
    assert_eq!(approved["body"], "Round per invoice line.", "reviewer edits win");
    let (_, status) = get_json(&gw.app, &base).await;
    assert_eq!((status["knowledge"].as_i64(), status["proposals"].as_i64()), (Some(3), Some(0)));

    // Project-level off hides Cortex for every session.
    let (st, s) = send_json(&gw.app, "PATCH", &format!("{base}/settings"), json!({ "enabled": false })).await;
    assert_eq!((st, s["enabled"].clone()), (StatusCode::OK, json!(false)));
    gw.seen.lock().unwrap().clear();
    post_raw(&gw.app, "/v1/chat/completions", ask, &[("x-eay-project", &id)]).await;
    let system = gw.seen.lock().unwrap().first().unwrap()["messages"][0]["content"].as_str().unwrap().to_string();
    assert!(!system.contains("[Project Cortex]"));
    let (st, _) = send_json(&gw.app, "POST", &format!("{base}/summaries/generate"), json!({})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "summaries need an explicit opt-in");
}

/// Summaries opt-in: estimate first, then generation through the router, cached by source hash.
#[tokio::test]
async fn cortex_summaries_are_generated_once_per_source_hash() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(dir.path().join("b.py"), "def b():\n    pass\n").unwrap();
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "S", "root": dir.path() })).await;
    let base = format!("/gateway/projects/{}/cortex", p["project"]["id"].as_str().unwrap());

    let (_, est) = get_json(&gw.app, &format!("{base}/summaries/estimate")).await;
    assert_eq!((est["files"].as_i64(), est["pending"].as_i64()), (Some(2), Some(2)), "{est}");

    send_json(&gw.app, "PATCH", &format!("{base}/settings"), json!({ "summaries_enabled": true })).await;
    let (st, r) = send_json(&gw.app, "POST", &format!("{base}/summaries/generate"), json!({})).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!((r["summarized"].as_i64(), r["remaining"].as_i64()), (Some(2), Some(0)), "{r}");
    assert!(dir.path().join(".eay/cortex/summaries/a.rs.md").is_file());

    let calls = gw.seen.lock().unwrap().len();
    let (_, again) = send_json(&gw.app, "POST", &format!("{base}/summaries/generate"), json!({})).await;
    assert_eq!(again["summarized"], 0);
    assert_eq!(gw.seen.lock().unwrap().len(), calls, "unchanged files are not re-summarized");

    send_json(&gw.app, "PATCH", &format!("{base}/settings"), json!({ "summaries_daily_token_cap": 1 })).await;
    std::fs::write(dir.path().join("a.rs"), "pub fn a() { changed() }\n").unwrap();
    let (_, capped) = send_json(&gw.app, "POST", &format!("{base}/summaries/generate"), json!({})).await;
    assert_eq!((capped["capped"].clone(), capped["summarized"].clone()), (json!(true), json!(0)));
}

/// #49: a structure question is answered from Cortex, with no list_dir/read_file round trips,
/// and the run is recorded with its file-read and cortex-call counts.
#[tokio::test]
async fn an_agent_answers_a_structure_question_from_cortex() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/auth")).unwrap();
    std::fs::write(dir.path().join("src/auth/session.rs"), "pub fn refresh_session() {}\n").unwrap();
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "A", "root": dir.path() })).await;
    let id = p["project"]["id"].as_str().unwrap().to_string();
    send_json(&gw.app, "PATCH", &format!("/gateway/projects/{id}/cortex/settings"), json!({ "min_files": 0 })).await;

    let (st, body) = post_raw(
        &gw.app,
        "/v1/chat/completions",
        json!({ "model": "auto", "messages": [{ "role": "user", "content": "WHERE: refresh_session" }] }),
        &[("x-eay-project", &id)],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // An exact symbol name returns its definitions directly.
    assert!(body.contains(r#"\"path\": \"src/auth/session.rs\""#) && body.contains(r#"\"line\": 1"#), "{body}");
    let called: Vec<String> = gw
        .seen
        .lock()
        .unwrap()
        .iter()
        .flat_map(|b| b["messages"].as_array().cloned().unwrap_or_default())
        .filter_map(|m| m["tool_calls"][0]["function"]["name"].as_str().map(String::from))
        .collect();
    assert!(called.iter().all(|n| !n.contains("eay_project")), "no file tools needed: {called:?}");

    let (_, usage) = get_json(&gw.app, &format!("/gateway/projects/{id}/usage")).await;
    let on = &usage["cortex_comparison"]["on"];
    assert_eq!(
        (on["runs"].as_i64(), on["avg_file_reads"].as_f64(), on["avg_cortex_calls"].as_f64()),
        (Some(1), Some(0.0), Some(1.0)),
        "{usage}"
    );
    assert_eq!(on["avg_turns"].as_f64(), Some(2.0));
}

/// The Core sits in the first system message, so an edit between two messages of a session must not
/// change it: the provider's prompt cache for the whole history would be lost. What did change in
/// Knowledge comes with the newest message instead.
#[tokio::test]
async fn a_session_keeps_its_first_core_and_hears_about_stale_knowledge() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/billing.rs"), "pub fn charge_card() {}\n").unwrap();
    // The first turn of a project writes this file, which would change the system message too.
    std::fs::create_dir_all(dir.path().join(".eay")).unwrap();
    std::fs::write(dir.path().join(".eay/rules.md"), "Be brief.\n").unwrap();
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "Shop", "root": dir.path() })).await;
    let id = p["project"]["id"].as_str().unwrap().to_string();
    let base = format!("/gateway/projects/{id}/cortex");
    send_json(&gw.app, "PATCH", &format!("{base}/settings"), json!({ "min_files": 0 })).await;
    send_json(&gw.app, "POST", &format!("{base}/rebuild"), json!({})).await;
    send_json(
        &gw.app,
        "POST",
        &format!("{base}/knowledge"),
        json!({ "kind": "pitfall", "title": "Card retries", "body": "Never retry on github.", "sources": ["src/billing.rs"] }),
    )
    .await;
    let ask = async |session: &str| {
        gw.seen.lock().unwrap().clear();
        let headers = [("x-eay-project", id.as_str()), ("x-eay-session-id", session)];
        let (st, body) = post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &headers).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        gw.seen.lock().unwrap().first().unwrap().clone()
    };
    let system = |sent: &Value| sent["messages"][0]["content"].as_str().unwrap().to_string();
    let newest = |sent: &Value| sent["messages"].as_array().unwrap().last().unwrap()["content"].to_string();

    let first = ask("s1").await;
    assert!(system(&first).contains("charge_card") && !newest(&first).contains("Card retries"), "{first}");

    std::fs::write(dir.path().join("src/billing.rs"), "pub fn charge_card() {}\npub fn refund() {}\n").unwrap();
    std::fs::create_dir_all(dir.path().join("src/tax")).unwrap();
    std::fs::write(dir.path().join("src/tax/rates.rs"), "pub fn vat() {}\n").unwrap();
    let second = ask("s1").await;
    assert_eq!(system(&first), system(&second), "byte-identical during a session");
    assert_eq!(first["tools"], second["tools"], "the note does not change which tools are offered");
    assert!(newest(&second).contains("(stale) Card retries"), "{second}");

    let third = ask("s1").await;
    let stale_notes = third["messages"].to_string().matches("(stale) Card retries").count();
    assert_eq!(stale_notes, 1, "the note is not saved with the session: {third}");

    let other = system(&ask("s2").await);
    assert!(other.contains("refund") && other.contains("(stale) Card retries"), "a new session starts from the current Core: {other}");

    // Changed settings are the user's choice and apply at once.
    send_json(&gw.app, "PATCH", &format!("{base}/settings"), json!({ "core_budget_tokens": 900 })).await;
    assert!(system(&ask("s1").await).contains("refund"));
}

/// Small projects skip Cortex: reading files directly is cheaper than the Core and tool schema.
/// The Map is still refreshed, and the run is recorded as Cortex off.
#[tokio::test]
async fn small_projects_skip_cortex_until_they_reach_min_files() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "Tiny", "root": dir.path() })).await;
    let id = p["project"]["id"].as_str().unwrap().to_string();
    let system_and_tools = |seen: &Seen| {
        let first = seen.lock().unwrap().first().unwrap().clone();
        let tools: Vec<String> =
            first["tools"].as_array().unwrap().iter().filter_map(|t| t["function"]["name"].as_str().map(String::from)).collect();
        (first["messages"][0]["content"].as_str().unwrap().to_string(), tools)
    };

    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-project", &id)]).await;
    let (system, tools) = system_and_tools(&gw.seen);
    assert!(!system.contains("[Project Cortex]"), "{system}");
    assert!(!tools.iter().any(|t| t.contains("eay_cortex")), "{tools:?}");
    assert!(dir.path().join(".eay/cortex/map.json").is_file(), "map still refreshed");
    let (_, usage) = get_json(&gw.app, &format!("/gateway/projects/{id}/usage")).await;
    let cmp = &usage["cortex_comparison"];
    assert!(cmp["off"]["requests"].as_i64().unwrap() >= 1 && cmp["on"]["requests"] == 0, "counted as Cortex off: {cmp}");

    for i in 0..3 {
        std::fs::write(dir.path().join(format!("m{i}.rs")), "pub fn f() {}\n").unwrap();
    }
    send_json(&gw.app, "PATCH", &format!("/gateway/projects/{id}/cortex/settings"), json!({ "min_files": 4 })).await;
    gw.seen.lock().unwrap().clear();
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[("x-eay-project", &id)]).await;
    let (system, tools) = system_and_tools(&gw.seen);
    assert!(system.contains("[Project Cortex]"), "{system}");
    assert_eq!(tools.iter().filter(|t| t.contains("eay_cortex")).count(), 1, "one cortex tool: {tools:?}");
}

/// Graph endpoint returns folder & file views, and an agent answers "which files use X" from
/// Cortex `imported_by` without calling any grep or file-read tools.
#[tokio::test]
async fn cortex_graph_endpoint_and_imported_by_answer_without_grep() {
    let gw = gateway(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/auth")).unwrap();
    std::fs::create_dir_all(dir.path().join("src/api")).unwrap();
    std::fs::write(dir.path().join("src/auth/token.ts"), "export function verifyToken() {}\n").unwrap();
    std::fs::write(
        dir.path().join("src/api/login.ts"),
        "import { verifyToken } from '../auth/token';\nexport function login() { verifyToken(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/api/refresh.ts"),
        "import { verifyToken } from '../auth/token';\nexport function refresh() { verifyToken(); }\n",
    )
    .unwrap();

    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "GraphApp", "root": dir.path() })).await;
    let id = p["project"]["id"].as_str().unwrap().to_string();
    let base = format!("/gateway/projects/{id}/cortex");
    send_json(&gw.app, "PATCH", &format!("{base}/settings"), json!({ "min_files": 0 })).await;

    // Folder-level graph aggregates src/api -> src/auth with weight 2.
    let (st, folder_graph) = get_json(&gw.app, &format!("{base}/graph?level=folder")).await;
    assert_eq!(st, StatusCode::OK, "{folder_graph}");
    assert_eq!(folder_graph["level"], "folder");
    assert_eq!(folder_graph["edges"][0]["from"], "src/api");
    assert_eq!(folder_graph["edges"][0]["to"], "src/auth");
    assert_eq!(folder_graph["edges"][0]["weight"], 2);

    // File-level graph centered on focus returns in_degree and stays under 300 nodes.
    let (st, file_graph) = get_json(&gw.app, &format!("{base}/graph?level=file&focus=src/auth/token.ts")).await;
    assert_eq!(st, StatusCode::OK, "{file_graph}");
    assert_eq!(file_graph["level"], "file");
    let nodes = file_graph["nodes"].as_array().unwrap();
    assert!(nodes.len() <= 300);
    let token_node = nodes.iter().find(|n| n["path"] == "src/auth/token.ts").unwrap();
    assert_eq!(token_node["in_degree"], 2);

    // Agent answers "which files use src/auth/token.ts" from Cortex `imported_by` without grep.
    gw.seen.lock().unwrap().clear();
    let ask = json!({
        "model": "auto",
        "stream": true,
        "messages": [{ "role": "user", "content": "which files use src/auth/token.ts" }]
    });
    let (st, body) = post_raw(&gw.app, "/v1/chat/completions", ask, &[("x-eay-project", &id)]).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("used by: src/api/login.ts, src/api/refresh.ts"), "{body}");

    let called: Vec<String> = gw
        .seen
        .lock()
        .unwrap()
        .iter()
        .flat_map(|b| b["messages"].as_array().cloned().unwrap_or_default())
        .filter_map(|m| m["tool_calls"][0]["function"]["name"].as_str().map(String::from))
        .collect();
    assert!(called.iter().any(|n| n == "mcp__eay_cortex__cortex"), "expected cortex tool call: {called:?}");
    assert!(called.iter().all(|n| !n.contains("eay_project")), "no grep/file tools allowed: {called:?}");
}

#[tokio::test]
async fn workspace_assistant_chains_control_tools() {
    let (base, seen) = start_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let engine = GatewayEngine::new(GatewayStore::new(dir.path()).unwrap());
    engine.store.connect_provider("deepseek", "sk-test", Some(&format!("{base}/ok/v1"))).unwrap();
    engine.store.set_provider_models("deepseek", &["mock-model".to_string()]).unwrap();
    engine.store.set_setting("provider_priority", &json!(["deepseek"]).to_string()).unwrap();
    eay_gateway::core::control::seed_assistant(&engine.store).unwrap();
    let project = engine.store.save_project(None, "Alpha App", "", &Value::Null, None).unwrap();
    let session = json!({ "id": "s1", "title": "Fix login", "projectId": project.id, "updatedAt": 1000, "messages": [] });
    engine.store.save_workspace_session("s1", &session).unwrap();
    let app = gateway_router(engine);

    let (st, body) = post_raw(
        &app,
        "/v1/chat/completions",
        json!({ "model": "agent/eay-assistant", "messages": [{ "role": "user", "content": "CHAIN: alpha" }] }),
        &[],
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let reply = serde_json::from_str::<Value>(&body).unwrap()["choices"][0]["message"]["content"].as_str().unwrap().to_string();
    assert!(reply.contains("Fix login"), "{reply}");
    // A normal run (no assistant agent) is never offered eay_control.
    post_raw(&app, "/v1/chat/completions", json!({ "model": "auto", "messages": hello() }), &[]).await;
    let last = seen.lock().unwrap().last().unwrap().clone();
    assert!(!last.to_string().contains("eay_control"), "eay_control leaked to a normal run");
}

#[tokio::test]
async fn assistant_settings_round_trip_and_limit_tools() {
    let gw = gateway(false).await;
    let req = |method: &str, uri: &str, body: Value| {
        Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap()
    };
    let get = gw.app.clone().oneshot(req("GET", "/gateway/assistant", json!({}))).await.unwrap();
    let cur: Value = serde_json::from_slice(&get.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!((cur["mode"].as_str(), cur["approval"].as_str()), (Some("standard"), Some("manual_for_writes")));

    let put = gw.app.clone().oneshot(req("PUT", "/gateway/assistant", json!({ "mode": "read_only", "model": "auto" }))).await.unwrap();
    assert_eq!(put.status(), StatusCode::OK);
    let bad = gw.app.clone().oneshot(req("PUT", "/gateway/assistant", json!({ "mode": "root" }))).await.unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let toggle = gw.app.clone().oneshot(req("PATCH", "/gateway/agents/eay-assistant/toggle", json!({}))).await.unwrap();
    assert_eq!(toggle.status(), StatusCode::BAD_REQUEST, "assistant must not be toggled off");

    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/eay-assistant", "messages": hello() }), &[]).await;
    let offered = gw.seen.lock().unwrap().last().unwrap()["tools"].to_string();
    assert!(offered.contains("mcp__eay_control__list_projects"), "{offered}");
}

#[tokio::test]
async fn agents_can_save_skills_after_a_person_approves() {
    let gw = gateway(false).await;
    for (name, policy) in [("asks", json!({})), ("trusted", json!({ "approval": "auto" })), ("reader", json!({ "mode": "read_only" }))] {
        post_raw(&gw.app, "/gateway/agents", json!({ "name": name, "model": "auto", "tool_policy": policy }), &[]).await;
    }
    let ask = |model: &str, skill: &str, headers: &'static [(&'static str, &'static str)]| {
        let (app, model, text) = (gw.app.clone(), model.to_string(), format!("SKILL:{skill}"));
        async move {
            let body = json!({ "model": model, "messages": [{ "role": "user", "content": text }] });
            let (st, body) = post_raw(&app, "/v1/chat/completions", body, headers).await;
            assert_eq!(st, StatusCode::OK, "{body}");
            body
        }
    };
    let saved = |name: &'static str| {
        let app = gw.app.clone();
        async move {
            let (_, list) = get_json(&app, "/gateway/skills").await;
            list["skills"].as_array().unwrap().iter().any(|s| s["name"] == name)
        }
    };

    let pending = tokio::spawn(ask("agent/asks", "made-by-agent", &[]));
    let mut id = None;
    for _ in 0..50 {
        let (_, list) = get_json(&gw.app, "/gateway/approvals").await;
        if let Some(a) = list["approvals"].as_array().and_then(|a| a.first()) {
            assert_eq!(a["tool"], "mcp__eay_skills__create_skill");
            id = a["id"].as_str().map(String::from);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!saved("made-by-agent").await, "nothing is saved before the approval");
    let id = id.expect("the write never waited for approval");
    post_raw(&gw.app, &format!("/gateway/approvals/{id}"), json!({ "approve": true }), &[]).await;
    pending.await.unwrap();
    assert!(saved("made-by-agent").await);

    ask("agent/trusted", "made-by-trusted", &[]).await;
    assert!(saved("made-by-trusted").await, "an explicit `auto` does not ask");
    ask("agent/reader", "made-by-reader", &[]).await;
    assert!(!saved("made-by-reader").await);
    let offered = |gw: &Gw| gw.seen.lock().unwrap().last().unwrap()["tools"].to_string();
    assert!(offered(&gw).contains("search_skills") && !offered(&gw).contains("create_skill"), "read_only keeps search");

    // A plain client that mentions skills, or a caller from another machine, gets no skill tools.
    for (model, headers) in [("auto", &[][..]), ("agent/trusted", &[("host", "gw.example.com")][..])] {
        ask(model, "made-by-stranger", headers).await;
        assert!(!offered(&gw).contains("eay_skills"), "{model}");
    }
    assert!(!saved("made-by-stranger").await);
}

/// The GitHub tools use the owner's account, so a session id from another machine does not bring them.
#[tokio::test]
async fn github_tools_need_an_admin_caller() {
    let gw = gateway(false).await;
    let store = GatewayStore::new(gw._dir.path()).unwrap();
    let auth = json!({ "token": "t", "login": "me", "name": null, "avatar_url": null, "auth_method": "pat", "scopes": [] });
    store.set_setting("github_integration_v1", &store.cipher.encrypt(&auth.to_string()).unwrap()).unwrap();
    for (host, offered) in [("localhost", true), ("gw.example.com", false)] {
        let body = json!({ "model": "auto", "messages": [{ "role": "user", "content": "list my github issues" }] });
        let (st, reply) = post_raw(&gw.app, "/v1/chat/completions", body, &[("host", host), ("x-eay-session-id", host)]).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        let tools = gw.seen.lock().unwrap().last().unwrap()["tools"].to_string();
        assert_eq!(tools.contains("mcp__eay_github__"), offered, "{host}: {tools}");
    }
}

/// Every way a request can be logged names the app that sent it.
#[tokio::test]
async fn every_usage_row_carries_the_app() {
    let gw = gateway(true).await;
    let app = [("x-eay-app", "my-app"), ("x-eay-source", "chat")];
    let chat = json!({ "model": "auto", "messages": hello() });
    // `auto` tries the rate-limited provider first, so this logs a failed attempt too.
    post_raw(&gw.app, "/v1/chat/completions", chat.clone(), &app).await;
    post_raw(&gw.app, "/v1/messages", json!({ "model": "auto", "max_tokens": 9, "messages": hello() }), &app).await;
    post_raw(&gw.app, "/v1/responses", json!({ "model": "auto", "input": "ping" }), &app).await;
    let (st, body) = post_raw(&gw.app, "/v1/embeddings", json!({ "model": "deepseek/mock-model", "input": "x" }), &app).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    post_raw(&gw.app, "/gateway/agents", json!({ "name": "lead", "model": "auto", "tool_policy": { "max_subagents": 2 } }), &[]).await;
    post_raw(&gw.app, "/v1/chat/completions", json!({ "model": "agent/lead", "messages": hello() }), &app).await;
    let (_, run) = send_json(&gw.app, "GET", "/gateway/usage?limit=100", json!(null)).await;
    let rows = run["usage"].as_array().unwrap();
    assert!(rows.iter().all(|r| r["app"] == "my-app"), "{rows:?}");
    assert!(rows.iter().any(|r| r["status"] == "error"), "{rows:?}");
    assert!(rows.iter().any(|r| r["status"] == "ok" && r["source"] == "chat"), "passthrough keeps the source: {rows:?}");
    assert!(rows.iter().any(|r| r["agent"] == "Helper"), "{rows:?}");

    // Runs started through a management route: a spawned subagent and a project task.
    let before = rows.len();
    let (_, sub) = post_raw(&gw.app, "/gateway/subagents", json!({ "role": "r", "model": "auto", "prompt": "SUB: hi" }), &app).await;
    let id = serde_json::from_str::<Value>(&sub).unwrap()["subagent"]["id"].as_str().unwrap().to_string();
    get_json(&gw.app, &format!("/gateway/subagents/{id}?wait=10")).await;
    let (_, p) = send_json(&gw.app, "POST", "/gateway/projects", json!({ "name": "P" })).await;
    let pid = p["project"]["id"].as_str().unwrap().to_string();
    let (st, t) = send_json(&gw.app, "POST", &format!("/gateway/projects/{pid}/tasks"), json!({ "title": "T" })).await;
    assert_eq!(st, StatusCode::OK, "{t}");
    let tid = t["task"]["id"].as_str().unwrap();
    let (st, body) = post_raw(&gw.app, &format!("/gateway/projects/{pid}/tasks/{tid}/run"), json!({}), &app).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let mut rows = Vec::new();
    for _ in 0..100 {
        let (_, all) = get_json(&gw.app, "/gateway/usage?limit=100").await;
        rows = all["usage"].as_array().unwrap().clone();
        if rows.iter().any(|r| r["source"] == "task-runner" && r["status"] == "success") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(rows.iter().any(|r| r["source"] == "task-runner"), "{rows:?}");
    assert!(rows.len() > before + 1 && rows.iter().all(|r| r["app"] == "my-app"), "{rows:?}");

    let (_, report) = get_json(&gw.app, "/gateway/analytics?app=my-app").await;
    assert_eq!(report["apps"][0]["requests"], rows.len(), "{report}");
    let (_, other) = get_json(&gw.app, "/gateway/analytics?app=other").await;
    assert_eq!(other["days"], json!([]));
}
