//! `/v1/messages` to a Claude upstream: the real router in front of a fake Anthropic API that records
//! what it receives. What it does depends on the API key.
#![allow(clippy::unwrap_used)]

use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use eay_gateway::core::{GatewayEngine, GatewayStore};
use eay_gateway::gateway_router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

type Seen = Arc<Mutex<Vec<(HeaderMap, String)>>>;

/// Holds an event the gateway does not know, a server tool's block, and a comment line.
const ANSWER: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-opus-5-6\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":200,\"cache_creation_input_tokens\":30,\"output_tokens\":1}}}\n\n",
    ": keep-alive\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"server_tool_use\",\"id\":\"s1\",\"name\":\"web_search\"}}\n\n",
    "event: brand_new\ndata: {\"type\":\"brand_new\",\"text\":\"h\u{e9}\"}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"pause_turn\"},\"safeguard_results\":[{\"type\":\"dangerous_tool_use\"}],\"usage\":{\"output_tokens\":7}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
);

fn failure(status: StatusCode, kind: &str) -> Response {
    let body = json!({ "type": "error", "error": { "type": kind, "message": "upstream says no" } });
    (status, [("retry-after", "7"), ("request-id", "req_up")], Json(body)).into_response()
}

async fn messages(State(seen): State<Seen>, headers: HeaderMap, body: String) -> Response {
    seen.lock().unwrap().push((headers.clone(), body.clone()));
    match headers["x-api-key"].to_str().unwrap() {
        "sk-limited" => failure(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error"),
        "sk-invalid" => failure(StatusCode::BAD_REQUEST, "invalid_request_error"),
        "sk-empty" => StatusCode::OK.into_response(),
        _ if serde_json::from_str::<Value>(&body).unwrap()["stream"] == true => {
            // Split in the middle of a line and of a character.
            let cut = ANSWER.find('\u{e9}').unwrap() + 1;
            let parts = [&ANSWER.as_bytes()[..cut], &ANSWER.as_bytes()[cut..]].map(|p| Ok::<_, std::io::Error>(Bytes::from_static(p)));
            ([("content-type", "text/event-stream")], Body::from_stream(futures::stream::iter(parts))).into_response()
        }
        _ => Json(json!({ "id": "msg_1", "type": "message", "content": [{ "type": "text", "text": "native" }], "stop_reason": "refusal",
            "usage": { "input_tokens": 10, "cache_read_input_tokens": 200, "cache_creation_input_tokens": 30, "output_tokens": 7 } }))
        .into_response(),
    }
}

async fn count(State(seen): State<Seen>, headers: HeaderMap, body: String) -> Response {
    seen.lock().unwrap().push((headers.clone(), body));
    match headers["x-api-key"].to_str().unwrap() {
        "sk-limited" => failure(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error"),
        _ => Json(json!({ "input_tokens": 42 })).into_response(),
    }
}

async fn openai(State(seen): State<Seen>, headers: HeaderMap, body: String) -> Response {
    seen.lock().unwrap().push((headers, body));
    let chunk =
        json!({ "id": "c", "model": "m", "choices": [{ "index": 0, "delta": { "content": "translated" }, "finish_reason": "stop" }] });
    ([("content-type", "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n")).into_response()
}

struct Gw {
    app: Router,
    engine: GatewayEngine,
    seen: Seen,
    base: String,
    _dir: tempfile::TempDir,
}

/// A gateway whose Anthropic provider has these keys, tried in order.
async fn gateway(keys: &[&str]) -> Gw {
    let seen = Seen::default();
    let upstream = Router::new()
        .route("/v1/messages", post(messages))
        .route("/v1/messages/count_tokens", post(count))
        .route("/v1/chat/completions", post(openai))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let engine = GatewayEngine::new(GatewayStore::new(dir.path()).unwrap());
    if let Some((first, more)) = keys.split_first() {
        engine.store.connect_provider("anthropic", first, Some(&base)).unwrap();
        for key in more {
            engine.store.save_account("anthropic", &json!({ "api_key": key }), Some(key), None).unwrap();
        }
    }
    Gw { app: gateway_router(engine.clone()), engine, seen, base, _dir: dir }
}

impl Gw {
    async fn post(&self, uri: &str, body: &str, headers: &[(&str, &str)]) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder().method("POST").uri(uri).header("content-type", "application/json");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = self.app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let (status, headers) = (resp.status(), resp.headers().clone());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
    }
    fn usage(&self) -> Vec<Value> {
        json!(self.engine.store.list_usage(100)).as_array().unwrap().clone()
    }
    fn sent(&self) -> Vec<(HeaderMap, Value)> {
        self.seen.lock().unwrap().iter().map(|(h, b)| (h.clone(), serde_json::from_str(b).unwrap())).collect()
    }
}

fn request(model: &str, stream: bool) -> Value {
    json!({
        "model": model, "max_tokens": 100, "stream": stream,
        "metadata": { "user_id": "u" }, "stop_sequences": ["X"], "top_k": 3, "from_the_future": { "z": 1, "a": [null] },
        "safeguards": [{ "type": "dangerous_tool_use", "classifier_context": { "v": 1 } }],
        "tool_choice": { "type": "tool", "name": "web_search" },
        "tools": [{ "type": "web_search_20260209", "name": "web_search", "max_uses": 2 }],
        "messages": [{ "role": "user", "content": [{ "type": "text", "text": "hi", "citations": { "enabled": true } }] }]
    })
}

#[tokio::test]
async fn the_body_the_betas_and_the_events_pass_through() {
    let gw = gateway(&["sk-ok"]).await;
    for model in ["claude-opus-5-6", "an/claude-opus-5-6"] {
        let headers = [("anthropic-beta", "new-1"), ("anthropic-beta", "new-2"), ("x-api-key", "client"), ("x-eay-app", "my-app")];
        let (status, headers, body) = gw.post("/v1/messages", &request(model, true).to_string(), &headers).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, ANSWER));
        assert_eq!(headers["content-type"], "text/event-stream");
        let (headers, sent) = gw.sent().pop().unwrap();
        assert_eq!(sent, request("claude-opus-5-6", true));
        assert_eq!((&headers["anthropic-beta"], &headers["x-api-key"]), (&"new-1,new-2".parse().unwrap(), &"sk-ok".parse().unwrap()));
    }
}

#[tokio::test]
async fn usage_is_recorded_for_streamed_and_plain_answers() {
    let gw = gateway(&["sk-ok"]).await;
    let (record, secret) = gw.engine.store.create_virtual_key("ci", None, None).unwrap();
    for stream in [true, false] {
        let auth = format!("Bearer {secret}");
        let headers = [("authorization", auth.as_str()), ("x-eay-app", "my-app")];
        let (status, _, body) = gw.post("/v1/messages", &request("claude-opus-5-6", stream).to_string(), &headers).await;
        assert_eq!(status, StatusCode::OK);
        assert!(stream || body.contains("\"stop_reason\":\"refusal\""), "{body}");
    }
    let rows = gw.usage();
    assert_eq!(rows.len(), 2);
    for row in rows {
        let numbers = ["input_tokens", "output_tokens", "cached_tokens"].map(|f| row[f].as_i64());
        assert_eq!(numbers, [Some(240), Some(7), Some(200)], "{row}");
        assert_eq!((&row["app"], &row["status"], &row["model"]), (&json!("my-app"), &json!("success"), &json!("claude-opus-5-6")));
    }
    // Cache writes show up in the price only.
    let price = eay_gateway::core::pricing::cost("claude-opus-5-6", 240, 7, 200, (30, 0));
    assert!((gw.engine.store.key_total_cost(&record.id) - 2.0 * price).abs() < 1e-9 && price > 0.0);
    let key = gw.engine.store.find_virtual_key(&secret).unwrap();
    assert_eq!((key.id, key.total_input_tokens, key.total_output_tokens), (record.id, 480, 14));
}

#[tokio::test]
async fn a_limited_or_silent_key_fails_over_and_a_limited_one_rests() {
    let gw = gateway(&["sk-limited", "sk-empty", "sk-ok"]).await;
    let body = request("claude-opus-5-6", false).to_string();
    for _ in 0..2 {
        assert_eq!(gw.post("/v1/messages", &body, &[]).await.0, StatusCode::OK);
    }
    let keys: Vec<String> = gw.sent().iter().map(|(h, _)| h["x-api-key"].to_str().unwrap().to_string()).collect();
    assert_eq!(keys, ["sk-limited", "sk-empty", "sk-ok", "sk-empty", "sk-ok"]);
    assert_eq!(gw.usage().iter().filter(|r| r["status"] == "error" && r["status_code"] == 429).count(), 1);
}

#[tokio::test]
async fn errors_keep_the_status_type_and_retry_time() {
    for (key, code, kind) in [("sk-invalid", 400, "invalid_request_error"), ("sk-limited", 429, "rate_limit_error")] {
        let gw = gateway(&[key]).await;
        let (status, headers, body) = gw.post("/v1/messages", &request("claude-opus-5-6", true).to_string(), &[]).await;
        assert_eq!(status.as_u16(), code);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"], json!({ "type": kind, "message": "upstream says no" }));
        assert_eq!((&headers["retry-after"], &headers["request-id"]), (&"7".parse().unwrap(), &"req_up".parse().unwrap()));
    }
}

#[tokio::test]
async fn another_provider_takes_over_translated_and_counts_once() {
    let gw = gateway(&["sk-limited"]).await;
    gw.engine.store.connect_provider("deepseek", "sk", Some(&gw.base)).unwrap();
    gw.engine.store.set_provider_models("deepseek", &["m".to_string()]).unwrap();
    gw.engine.store.set_setting("provider_priority", r#"["anthropic","deepseek"]"#).unwrap();
    gw.engine.store.set_setting("auto_models_per_provider", "1").unwrap();
    // One request a minute: handing over must not count as a second one.
    let (_, secret) = gw.engine.store.create_virtual_key("ci", None, Some(1)).unwrap();
    let body = json!({ "model": "auto", "max_tokens": 9, "messages": [{ "role": "user", "content": "hi" }] }).to_string();
    let (status, _, answer) = gw.post("/v1/messages", &body, &[("x-api-key", &secret)]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap()["content"][0]["text"], "translated");
    let asked = gw.sent().iter().filter(|(h, _)| h.contains_key("x-api-key")).count();
    assert_eq!(asked, 1, "Claude is not asked twice");
    assert_eq!(gw.post("/v1/messages", &body, &[("x-api-key", &secret)]).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn gateway_features_still_translate() {
    let gw = gateway(&["sk-ok"]).await;
    let mut body = request("claude-opus-5-6", true);
    body["messages"][0]["content"] = json!("my key is sk-ant-REDACTED");
    gw.post("/v1/messages", &body.to_string(), &[("x-eay-redact", "true")]).await;
    gw.post("/v1/messages", &body.to_string(), &[("x-eay-session-id", "s1")]).await;
    let sent = gw.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|(_, b)| b["metadata"].is_null()), "translated bodies hold known fields only");
    assert!(!sent[0].1.to_string().contains("sk-ant-REDACTED"));
}

#[tokio::test]
async fn tokens_are_counted_by_claude_only() {
    let uri = "/v1/messages/count_tokens";
    let gw = gateway(&["sk-limited", "sk-ok"]).await;
    let body = request("claude-opus-5-6", false).to_string();
    let (status, _, answer) = gw.post(uri, &body, &[]).await;
    assert_eq!((status, answer.as_str()), (StatusCode::OK, r#"{"input_tokens":42}"#));
    assert!(gw.usage().is_empty());
    gw.post(uri, &body, &[]).await;
    assert_eq!(gw.sent().len(), 4, "a counting limit does not bench the key");

    let (status, _, answer) = gateway(&[]).await.post(uri, &body, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap()["type"], "error");
}

#[tokio::test]
async fn a_body_that_is_not_json_is_refused() {
    let gw = gateway(&["sk-ok"]).await;
    for uri in ["/v1/messages", "/v1/messages/count_tokens"] {
        assert_eq!(gw.post(uri, "{", &[]).await.0, StatusCode::BAD_REQUEST);
    }
    assert!(gw.sent().is_empty());
}

#[tokio::test]
async fn the_token_saver_shortens_command_output_only_when_it_is_on() {
    let gw = gateway(&["sk-ok"]).await;
    gw.engine.store.connect_provider("deepseek", "sk", Some(&gw.base)).unwrap();
    let output = format!("On branch main\nChanges not staged for commit:\n{}", "  (use \"git add <file>...\" to update)\n".repeat(20));
    let call = json!({ "type": "tool_use", "id": "t", "name": "Bash", "input": { "command": "git status" } });
    let ask = |model: &str, error: bool| {
        let result = json!({ "type": "tool_result", "tool_use_id": "t", "content": output, "is_error": error });
        json!({ "model": model, "max_tokens": 9, "messages": [{ "role": "assistant", "content": [call] }, { "role": "user", "content": [result] }] }).to_string()
    };
    let call = json!({ "id": "t", "type": "function", "function": { "name": "shell", "arguments": "{\"command\":\"git status\"}" } });
    let chat = json!({ "model": "deepseek/m", "messages": [{ "role": "assistant", "tool_calls": [call] }, { "role": "tool", "tool_call_id": "t", "content": output }] }).to_string();
    let responses = json!({ "model": "deepseek/m", "input": [
        { "type": "function_call", "call_id": "t", "name": "shell", "arguments": "{\"command\":[\"bash\",\"-lc\",\"git status\"]}" },
        { "type": "function_call_output", "call_id": "t", "output": output },
    ]})
    .to_string();
    let requests = [
        ("/v1/messages", ask("claude-opus-5-6", false), true),
        ("/v1/messages", ask("claude-opus-5-6", true), false),
        ("/v1/messages", ask("deepseek/m", false), true),
        ("/v1/messages", ask("deepseek/m", true), false),
        ("/v1/messages/count_tokens", ask("claude-opus-5-6", false), true),
        ("/v1/chat/completions", chat, true),
        ("/v1/responses", responses, true),
    ];
    let (on, off): (&[_], &[_]) = (&[("x-eay-token-saver", "true")], &[("x-eay-token-saver", "false")]);
    // Off without the setting, on with the header; on with the setting, off with the header.
    for (setting, headers, active) in [(false, &[][..], false), (false, on, true), (true, &[][..], true), (true, off, false)] {
        let body = json!({ "token_saver": setting }).to_string();
        let (status, _, answer) = gw.post("/gateway/settings", &body, &[]).await;
        assert!(status == 200 && answer.contains(&format!("\"token_saver\":{setting}")), "{status} {answer}");
        for (uri, body, can) in &requests {
            let (status, _, answer) = gw.post(uri, body, headers).await;
            assert_eq!(status, 200, "{uri} {answer}");
            let sent = gw.seen.lock().unwrap().last().unwrap().1.clone();
            assert!(sent.contains("On branch main"), "{uri}");
            assert_eq!(sent.contains("shortened by eay-gateway"), active && *can, "{uri} {sent}");
            assert_eq!(sent.contains("git add <file>"), !(active && *can), "{uri}");
        }
    }
    let rows = gw.usage();
    let saved = |model: &str| rows.iter().filter(|r| r["model"] == model).map(|r| r["saved_chars"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!(saved("claude-opus-5-6").iter().filter(|n| **n > 500).count(), 2, "{rows:?}");
    assert_eq!(saved("m").iter().filter(|n| **n > 500).count(), 6, "{rows:?}");
    let total: i64 = rows.iter().map(|r| r["saved_chars"].as_i64().unwrap()).sum();
    let analytics = gw.engine.store.analytics(None, 0, None);
    assert_eq!(analytics["days"][0]["saved_estimate"], total / 4, "{analytics}");
}
