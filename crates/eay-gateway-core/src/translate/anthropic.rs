use super::extract_text;
use super::media::{extract_file_part, extract_image_part, infer_mime, parse_data_url};
use serde_json::{json, Value};
use uuid::Uuid;

/// Copies the client's `cache_control` markers onto the blocks built for Claude. Other providers that
/// speak the Anthropic format never get the field.
struct CacheMarkers {
    claude: bool,
    found: bool,
}

impl CacheMarkers {
    fn carry(&mut self, from: &Value, block: &mut Value) {
        if self.claude && from["cache_control"].is_object() {
            block["cache_control"] = from["cache_control"].clone();
            self.found = true;
        }
    }
}

/// Marks the last block Claude accepts a cache breakpoint on (not thinking, not empty text).
fn mark_last_block(blocks: Option<&mut Value>) {
    let markable = |b: &&mut Value| match b["type"].as_str() {
        Some("text") => b["text"].as_str().is_some_and(|t| !t.is_empty()),
        Some("thinking" | "redacted_thinking") => false,
        _ => true,
    };
    if let Some(b) = blocks.and_then(|b| b.as_array_mut()).and_then(|a| a.iter_mut().rev().find(markable)) {
        b["cache_control"] = json!({ "type": "ephemeral" });
    }
}

/// Breakpoints for a request that brought none: tools, system, the end of the previous request and the
/// end of this one. That is Anthropic's limit of four per request.
fn add_cache_breakpoints(out: &mut Value) {
    mark_last_block(out.get_mut("tools"));
    mark_last_block(out.get_mut("system"));
    let Some(turns) = out["messages"].as_array_mut().filter(|t| !t.is_empty()) else { return };
    let last = turns.len() - 1;
    if let Some(previous) = turns.iter().rposition(|t| t["role"] == "assistant").and_then(|i| i.checked_sub(1)) {
        mark_last_block(turns[previous].get_mut("content"));
    }
    mark_last_block(turns[last].get_mut("content"));
}

/// Claude 4.7 and later only take adaptive thinking. A Claude name without a version counts as new.
fn thinks_adaptively(model: &str) -> bool {
    let m = model.to_ascii_lowercase().replace(['.', '@'], "-");
    let Some((_, name)) = m.split_once("claude-") else { return false };
    let mut parts = name.split('-').skip_while(|p| p.parse::<u32>().is_err()).map(|p| p.parse::<u32>().ok());
    let Some(major) = parts.next().flatten() else { return true };
    // `claude-opus-4-20250514`: a date is not a minor version.
    let minor = parts.next().flatten().filter(|n| *n < 100).unwrap_or(0);
    (major, minor) >= (4, 7)
}

fn replays_thinking(out: &Value) -> bool {
    let blocks = out["messages"].as_array().into_iter().flatten().filter_map(|m| m["content"].as_array()).flatten();
    blocks.into_iter().any(|b| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")))
}

/// Beta that `drop_stale_thinking` needs in the `anthropic-beta` header.
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// Newer Claude models reject a replayed thinking block when the system prompt, tools or history changed
/// since. The gateway changes those itself (memory, skills), so ask Claude to drop such blocks instead.
/// Returns whether the request now needs `THINKING_BINDING_BETA`. Only for Anthropic's own API.
pub fn drop_stale_thinking(out: &mut Value) -> bool {
    let needed = needs_thinking_binding(out);
    if needed {
        bind_thinking(&mut out["thinking"]);
    }
    needed
}

pub fn needs_thinking_binding(body: &Value) -> bool {
    body["thinking"]["type"] == "adaptive" && body["thinking"]["block_binding"].is_null() && replays_thinking(body)
}

pub fn bind_thinking(thinking: &mut Value) {
    thinking["block_binding"] = json!({ "prefix_mismatch_behavior": "drop_block" });
}

/// Whether `model` takes the thinking and sampling fields of a body written for another Claude model.
pub fn accepts_as_is(body: &Value, model: &str) -> bool {
    if thinks_adaptively(model) {
        body["thinking"]["type"] != "enabled" && ["temperature", "top_p", "top_k"].iter().all(|f| body[*f].is_null())
    } else {
        body["thinking"]["type"] != "adaptive" && body["output_config"].is_null()
    }
}

pub fn openai_to_anthropic(body: &Value, model: &str) -> Value {
    let mut cache = CacheMarkers { claude: model.to_ascii_lowercase().contains("claude"), found: false };
    let mut system_blocks: Vec<Value> = Vec::new();
    let mut turns = Vec::new();

    if let Some(messages) = body.get("messages").and_then(|m| m.as_array()) {
        for m in messages {
            let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("");
            if role == "system" || role == "developer" {
                // `/v1/messages` keeps the client's own blocks next to the joined text.
                let parts = m["system_blocks"].as_array().or(m["content"].as_array()).filter(|_| cache.claude);
                if let Some(parts) = parts.filter(|p| p.iter().any(|b| b["cache_control"].is_object())) {
                    for p in parts {
                        if let Some(t) = p["text"].as_str().filter(|t| !t.is_empty()) {
                            let mut block = json!({ "type": "text", "text": t });
                            cache.carry(p, &mut block);
                            system_blocks.push(block);
                        }
                    }
                    continue;
                }
                let txt = extract_text(m.get("content").unwrap_or(&Value::Null));
                if !txt.is_empty() {
                    system_blocks.push(json!({ "type": "text", "text": txt }));
                }
                continue;
            }
            if role == "tool" {
                let mut block = json!({
                    "type": "tool_result",
                    "tool_use_id": m.get("tool_call_id").and_then(|t| t.as_str()).unwrap_or(""),
                    "content": extract_text(m.get("content").unwrap_or(&Value::Null)),
                });
                cache.carry(m, &mut block);
                turns.push(json!({ "role": "user", "content": [block] }));
            } else if role == "assistant" {
                // Signed thinking from an earlier Claude turn must come first, unchanged.
                let mut blocks: Vec<Value> = m["thinking_blocks"].as_array().cloned().unwrap_or_default();
                if cache.claude {
                    // Reasoning from another model in the same chat has no signature, and Claude rejects it.
                    blocks.retain(|b| b["type"] != "thinking" || b["signature"].as_str().is_some_and(|s| !s.is_empty()));
                }
                let txt = extract_text(m.get("content").unwrap_or(&Value::Null));
                if !txt.is_empty() {
                    let mut block = json!({ "type": "text", "text": txt });
                    cache.carry(m, &mut block);
                    blocks.push(block);
                }
                if let Some(calls) = m.get("tool_calls").and_then(|t| t.as_array()) {
                    for c in calls {
                        let fn_obj = c.get("function").cloned().unwrap_or(json!({}));
                        let args_str = fn_obj.get("arguments").and_then(|a| a.as_str()).unwrap_or("{}");
                        let args_val: Value = serde_json::from_str(args_str).unwrap_or(json!({}));
                        let mut block = json!({
                            "type": "tool_use",
                            "id": c.get("id").and_then(|i| i.as_str()).unwrap_or(&format!("toolu_{}", Uuid::new_v4().simple())),
                            "name": fn_obj.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                            "input": args_val,
                        });
                        cache.carry(c, &mut block);
                        blocks.push(block);
                    }
                }
                if !blocks.is_empty() {
                    turns.push(json!({ "role": "assistant", "content": blocks }));
                }
            } else {
                turns.push(json!({
                    "role": "user",
                    "content": anthropic_user_blocks(m.get("content").unwrap_or(&Value::Null), &mut cache),
                }));
            }
        }
    }

    let adaptive = thinks_adaptively(model);
    // Thinking counts towards max_tokens, and these models think unless told otherwise.
    let default_max = if adaptive { 32_000 } else { 8192 };
    let mut max_tokens =
        body.get("max_tokens").or_else(|| body.get("max_completion_tokens")).and_then(|v| v.as_u64()).unwrap_or(default_max);
    let thinking_budget = super::reasoning_effort(body)
        .map(|e| body["thinking_budget_tokens"].as_u64().unwrap_or_else(|| super::effort_to_budget(e)).max(1024));
    if let Some(b) = thinking_budget {
        // Anthropic requires max_tokens > budget_tokens.
        max_tokens = max_tokens.max(b + 4096);
    }

    let mut out = json!({
        "model": model,
        "messages": turns,
        "max_tokens": max_tokens,
    });

    if cache.found && !system_blocks.is_empty() {
        out["system"] = json!(system_blocks);
    } else if !system_blocks.is_empty() {
        let joined = system_blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n\n");
        out["system"] = json!(joined);
    }
    if adaptive {
        // These models reject `budget_tokens` and `temperature`; effort is the only control.
        let effort = super::reasoning_effort(body).map(|e| body["claude_effort"].as_str().unwrap_or(e));
        if let Some(effort) = effort {
            out["output_config"] = json!({ "effort": if effort == "minimal" { "low" } else { effort } });
        }
        if effort.is_some() || replays_thinking(&out) {
            // Without `display` the reasoning text comes back empty.
            out["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
        }
    } else if let Some(b) = thinking_budget {
        out["thinking"] = json!({ "type": "enabled", "budget_tokens": b });
    } else if let Some(temp) = body.get("temperature") {
        // Anthropic rejects a custom temperature while thinking is on.
        out["temperature"] = temp.clone();
    }
    if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
        let mut anthropic_tools = Vec::new();
        for t in tools {
            if let Some(fn_obj) = t.get("function") {
                let mut tool = json!({
                    "name": fn_obj.get("name").unwrap_or(&json!("")),
                    "description": fn_obj.get("description").unwrap_or(&json!("")),
                    "input_schema": fn_obj.get("parameters").unwrap_or(&json!({"type": "object", "properties": {}})),
                });
                cache.carry(t, &mut tool);
                anthropic_tools.push(tool);
            }
        }
        if !anthropic_tools.is_empty() {
            out["tools"] = Value::Array(anthropic_tools);
        }
    }
    if cache.claude {
        if let Some(text) = out["system"].as_str().map(String::from) {
            out["system"] = json!([{ "type": "text", "text": text }]);
        }
        if !cache.found {
            add_cache_breakpoints(&mut out);
        }
    }

    out
}

/// Claude OAuth tokens are only accepted for requests that identify as Claude Code.
pub const CLAUDE_CODE_SYSTEM: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

pub fn openai_to_claude_oauth(body: &Value, model: &str) -> Value {
    let mut out = openai_to_anthropic(body, model);
    let mut system = vec![json!({ "type": "text", "text": CLAUDE_CODE_SYSTEM })];
    match out.get("system") {
        Some(Value::String(sys)) => system.push(json!({ "type": "text", "text": sys })),
        Some(Value::Array(blocks)) => system.extend(blocks.iter().cloned()),
        _ => {}
    }
    out["system"] = json!(system);
    out["stream"] = json!(true);
    out
}

fn anthropic_user_blocks(content: &Value, cache: &mut CacheMarkers) -> Vec<Value> {
    let mut blocks = Vec::new();
    match content {
        Value::String(t) => blocks.push(json!({ "type": "text", "text": t })),
        Value::Array(parts) => {
            for p in parts {
                let built = blocks.len();
                if let Some(t) = p.as_str() {
                    blocks.push(json!({ "type": "text", "text": t }));
                } else if matches!(p["type"].as_str(), Some("text" | "input_text")) {
                    blocks.push(json!({ "type": "text", "text": p["text"].as_str().unwrap_or("") }));
                } else if let Some((url, _)) = extract_image_part(p) {
                    if let Some((mime, data)) = parse_data_url(url) {
                        blocks.push(json!({
                            "type": "image",
                            "source": { "type": "base64", "media_type": mime, "data": data },
                        }));
                    } else if url.starts_with("http://") || url.starts_with("https://") {
                        blocks.push(json!({
                            "type": "image",
                            "source": { "type": "url", "url": url },
                        }));
                    }
                } else if p["type"] == "document" && p["source"].is_object() {
                    blocks.push(json!({ "type": "document", "source": p["source"] }));
                } else if let Some((data_or_url, filename, explicit_mime)) = extract_file_part(p) {
                    if let Some((mime, data)) = parse_data_url(data_or_url) {
                        blocks.push(json!({
                            "type": "document",
                            "source": { "type": "base64", "media_type": mime, "data": data },
                        }));
                    } else if data_or_url.starts_with("http://") || data_or_url.starts_with("https://") {
                        blocks.push(json!({
                            "type": "document",
                            "source": { "type": "url", "url": data_or_url },
                        }));
                    } else {
                        let mime = explicit_mime.unwrap_or_else(|| infer_mime(filename.unwrap_or(""), "application/pdf"));
                        blocks.push(json!({
                            "type": "document",
                            "source": { "type": "base64", "media_type": mime, "data": data_or_url },
                        }));
                    }
                }
                if let Some(block) = blocks.get_mut(built) {
                    cache.carry(p, block);
                }
            }
        }
        _ => {}
    }
    if blocks.is_empty() {
        blocks.push(json!({ "type": "text", "text": "" }));
    }
    blocks
}

/// Keeps a client block's `cache_control` on its OpenAI-style counterpart (see [`super::strip_gateway_fields`]).
fn with_marker(mut to: Value, from: &Value) -> Value {
    if from["cache_control"].is_object() {
        to["cache_control"] = from["cache_control"].clone();
    }
    to
}

/// Converts an Anthropic `/v1/messages` request body into OpenAI `/v1/chat/completions` format.
pub fn anthropic_to_openai(body: &Value) -> Value {
    let mut messages = Vec::new();
    match &body["system"] {
        Value::String(s) if !s.is_empty() => messages.push(json!({ "role": "system", "content": s })),
        Value::Array(arr) => {
            let txt: Vec<&str> = arr.iter().filter_map(|b| b["text"].as_str()).collect();
            if !txt.is_empty() {
                let mut msg = json!({ "role": "system", "content": txt.join("\n\n") });
                if arr.iter().any(|b| b["cache_control"].is_object()) {
                    msg["system_blocks"] = json!(arr);
                }
                messages.push(msg);
            }
        }
        _ => {}
    }

    for m in body["messages"].as_array().into_iter().flatten() {
        let role = m["role"].as_str().unwrap_or("user");
        match &m["content"] {
            Value::String(s) => messages.push(json!({ "role": role, "content": s })),
            Value::Array(blocks) if role == "assistant" => {
                let mut text = String::new();
                let mut text_cache = &Value::Null;
                let mut tool_calls = Vec::new();
                let mut thinking: Vec<Value> = Vec::new();
                for b in blocks {
                    match b["type"].as_str().unwrap_or("") {
                        "text" => {
                            text.push_str(b["text"].as_str().unwrap_or(""));
                            if b["cache_control"].is_object() {
                                text_cache = b;
                            }
                        }
                        // Claude must get its signed thinking back with the tool calls it made.
                        "thinking" | "redacted_thinking" => thinking.push(b.clone()),
                        "tool_use" => {
                            let args = serde_json::to_string(&b["input"]).unwrap_or_else(|_| "{}".into());
                            let call = json!({
                                "id": b["id"].as_str().unwrap_or(""),
                                "type": "function",
                                "function": { "name": b["name"].as_str().unwrap_or(""), "arguments": args },
                            });
                            tool_calls.push(with_marker(call, b));
                        }
                        _ => {}
                    }
                }
                let mut msg = with_marker(json!({ "role": "assistant", "content": text }), text_cache);
                if !tool_calls.is_empty() {
                    msg["tool_calls"] = Value::Array(tool_calls);
                }
                if !thinking.is_empty() {
                    msg["thinking_blocks"] = Value::Array(thinking);
                }
                messages.push(msg);
            }
            Value::Array(blocks) => {
                let mut user_parts = Vec::new();
                for b in blocks {
                    match b["type"].as_str().unwrap_or("") {
                        "text" => user_parts.push(with_marker(json!({ "type": "text", "text": b["text"].as_str().unwrap_or("") }), b)),
                        "image" => {
                            let src = &b["source"];
                            let url = if src["type"] == "base64" {
                                format!(
                                    "data:{};base64,{}",
                                    src["media_type"].as_str().unwrap_or("image/png"),
                                    src["data"].as_str().unwrap_or("")
                                )
                            } else {
                                src["url"].as_str().unwrap_or("").to_string()
                            };
                            if !url.is_empty() {
                                user_parts.push(with_marker(json!({ "type": "image_url", "image_url": { "url": url } }), b));
                            }
                        }
                        "document" => {
                            let src = &b["source"];
                            if src["type"] == "base64" {
                                let data_url = format!(
                                    "data:{};base64,{}",
                                    src["media_type"].as_str().unwrap_or("application/pdf"),
                                    src["data"].as_str().unwrap_or("")
                                );
                                user_parts.push(with_marker(json!({ "type": "file", "file": { "file_data": data_url } }), b));
                            } else if let Some(u) = src["url"].as_str() {
                                user_parts.push(with_marker(json!({ "type": "file", "file": { "file_url": u } }), b));
                            }
                        }
                        "tool_result" => {
                            if !user_parts.is_empty() {
                                messages.push(json!({ "role": role, "content": std::mem::take(&mut user_parts) }));
                            }
                            let content = match &b["content"] {
                                Value::String(s) => s.clone(),
                                other => extract_text(other),
                            };
                            let msg = json!({
                                "role": "tool",
                                "tool_call_id": b["tool_use_id"].as_str().unwrap_or(""),
                                "content": content,
                            });
                            // The marker may sit on the result or on a block inside it; the text is merged here.
                            let inner = b["content"].as_array().and_then(|a| a.iter().rfind(|p| p["cache_control"].is_object()));
                            messages.push(with_marker(msg, inner.filter(|_| b["cache_control"].is_null()).unwrap_or(b)));
                        }
                        _ => {}
                    }
                }
                if !user_parts.is_empty() {
                    messages.push(json!({ "role": role, "content": user_parts }));
                }
            }
            _ => {}
        }
    }

    let mut out = json!({
        "model": body["model"].as_str().unwrap_or("auto"),
        "messages": messages,
        "stream": body["stream"].as_bool().unwrap_or(false),
    });
    if let Some(mt) = body.get("max_tokens") {
        out["max_tokens"] = mt.clone();
    }
    if let Some(t) = body.get("temperature") {
        out["temperature"] = t.clone();
    }
    // Claude Code's "think" / "think hard" / "ultrathink" become a reasoning effort every upstream
    // understands; the exact budget rides along so a Claude upstream gets it back unchanged.
    match body["thinking"]["type"].as_str() {
        Some("enabled") => {
            let budget = body["thinking"]["budget_tokens"].as_u64().unwrap_or(10_000);
            out["reasoning_effort"] = json!(super::budget_to_effort(budget));
            out["thinking_budget_tokens"] = json!(budget);
        }
        Some("disabled") => {}
        kind => {
            let effort = body["output_config"]["effort"].as_str().or((kind == Some("adaptive")).then_some("medium"));
            if let Some(effort) = effort {
                // Other upstreams may not know Claude's top levels; a Claude upstream gets the exact one.
                out["reasoning_effort"] = json!(if matches!(effort, "xhigh" | "max") { "high" } else { effort });
                out["claude_effort"] = json!(effort);
            }
        }
    }
    if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
        let oa_tools: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                t["name"].as_str().map(|name| {
                    let tool = json!({
                        "type": "function",
                        "function": {
                            "name": name,
                            "description": t.get("description").cloned().unwrap_or(json!("")),
                            "parameters": t.get("input_schema").cloned().unwrap_or(json!({ "type": "object", "properties": {} })),
                        }
                    });
                    with_marker(tool, t)
                })
            })
            .collect();
        if !oa_tools.is_empty() {
            out["tools"] = Value::Array(oa_tools);
        }
    }
    out
}

/// Converts a non-streaming OpenAI `chat.completion` response into an Anthropic `message` object.
pub fn openai_completion_to_anthropic(resp: &Value, requested_model: &str) -> Value {
    let choice = &resp["choices"][0];
    let msg = &choice["message"];
    let mut content: Vec<Value> = match msg["thinking_blocks"].as_array() {
        Some(blocks) => blocks.clone(),
        // Reasoning from a non-Claude upstream has no signature; show it as unsigned thinking.
        None => msg["reasoning_content"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|t| vec![json!({ "type": "thinking", "thinking": t, "signature": "" })])
            .unwrap_or_default(),
    };
    if let Some(txt) = msg["content"].as_str().filter(|s| !s.is_empty()) {
        content.push(json!({ "type": "text", "text": txt }));
    }
    for tc in msg["tool_calls"].as_array().into_iter().flatten() {
        let input: Value = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
        content.push(json!({
            "type": "tool_use",
            "id": tc["id"].as_str().unwrap_or(""),
            "name": tc["function"]["name"].as_str().unwrap_or(""),
            "input": input,
        }));
    }
    let stop_reason = match choice["finish_reason"].as_str().unwrap_or("stop") {
        "tool_calls" => "tool_use",
        "length" => "max_tokens",
        _ => "end_turn",
    };
    json!({
        "id": resp["id"].as_str().map(String::from).unwrap_or_else(|| format!("msg_{}", Uuid::new_v4().simple())),
        "type": "message",
        "role": "assistant",
        "model": resp["model"].as_str().unwrap_or(requested_model),
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": null,
        "usage": anthropic_usage(&resp["usage"]),
    })
}

/// Anthropic counts cached input apart from `input_tokens`, OpenAI as part of `prompt_tokens`.
fn anthropic_usage(usage: &Value) -> Value {
    let details = &usage["prompt_tokens_details"];
    let [input, output, cached, written] =
        [&usage["prompt_tokens"], &usage["completion_tokens"], &details["cached_tokens"], &details["cache_write_tokens"]]
            .map(|n| n.as_i64().unwrap_or(0));
    json!({
        "input_tokens": (input - cached - written).max(0),
        "cache_creation_input_tokens": written,
        "cache_read_input_tokens": cached,
        "output_tokens": output,
    })
}

/// Stateful converter from OpenAI `chat.completion.chunk` SSE lines to Anthropic SSE events.
/// Blocks are emitted in order (thinking, text, tool_use), each with its own index.
pub struct OpenAiToAnthropicSse {
    msg_id: String,
    model: String,
    started: bool,
    /// Index of the open thinking or text block, if one is open.
    thinking_block: Option<usize>,
    text_block: Option<usize>,
    next_index: usize,
    tool_blocks: std::collections::HashMap<usize, usize>,
    /// Known once the answer is complete. Its usage can still follow in a chunk of its own.
    stop_reason: Option<&'static str>,
    usage: Value,
    finished: bool,
}

impl OpenAiToAnthropicSse {
    pub fn new(model: String) -> Self {
        Self {
            msg_id: format!("msg_{}", Uuid::new_v4().simple()),
            model,
            started: false,
            thinking_block: None,
            text_block: None,
            next_index: 0,
            tool_blocks: std::collections::HashMap::new(),
            stop_reason: None,
            usage: anthropic_usage(&Value::Null),
            finished: false,
        }
    }

    fn event(name: &str, data: Value) -> String {
        format!("event: {name}\ndata: {}\n\n", serde_json::to_string(&data).unwrap_or_default())
    }

    fn ensure_started(&mut self, out: &mut String) {
        if !self.started {
            self.started = true;
            out.push_str(&Self::event(
                "message_start",
                json!({
                    "type": "message_start",
                    "message": {
                        "id": self.msg_id, "type": "message", "role": "assistant",
                        "content": [], "model": self.model, "stop_reason": null, "stop_sequence": null,
                        "usage": { "input_tokens": 0, "output_tokens": 0 }
                    }
                }),
            ));
        }
    }

    fn open_block(&mut self, out: &mut String, block: Value) -> usize {
        let idx = self.next_index;
        self.next_index += 1;
        out.push_str(&Self::event("content_block_start", json!({ "type": "content_block_start", "index": idx, "content_block": block })));
        idx
    }

    fn close(out: &mut String, slot: &mut Option<usize>) {
        if let Some(idx) = slot.take() {
            out.push_str(&Self::event("content_block_stop", json!({ "type": "content_block_stop", "index": idx })));
        }
    }

    fn delta(out: &mut String, idx: usize, delta: Value) {
        out.push_str(&Self::event("content_block_delta", json!({ "type": "content_block_delta", "index": idx, "delta": delta })));
    }

    pub fn feed_sse_chunk(&mut self, chunk_str: &str) -> String {
        let mut out = String::new();
        for line in chunk_str.lines() {
            let Some(data) = line.trim().strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                self.finish_into(&mut out);
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(data) else { continue };
            if let Some(err) = ev["error"]["message"].as_str() {
                out.push_str(&Self::event("error", json!({ "type": "error", "error": { "type": "api_error", "message": err } })));
                continue;
            }
            self.ensure_started(&mut out);
            let d = &ev["choices"][0]["delta"];
            if let Some(data) = d["redacted_thinking"].as_str() {
                Self::close(&mut out, &mut self.thinking_block);
                Self::close(&mut out, &mut self.text_block);
                let idx = self.open_block(&mut out, json!({ "type": "redacted_thinking", "data": data }));
                Self::close(&mut out, &mut Some(idx));
            }
            if let Some(t) = d["reasoning_content"].as_str().filter(|s| !s.is_empty()) {
                let idx = match self.thinking_block {
                    Some(i) => i,
                    None => {
                        Self::close(&mut out, &mut self.text_block);
                        let i = self.open_block(&mut out, json!({ "type": "thinking", "thinking": "" }));
                        self.thinking_block = Some(i);
                        i
                    }
                };
                Self::delta(&mut out, idx, json!({ "type": "thinking_delta", "thinking": t }));
            }
            if let Some(sig) = d["thinking_signature"].as_str().filter(|s| !s.is_empty()) {
                // Claude can sign a block whose text it keeps hidden, and more blocks can follow this one.
                let idx = self.thinking_block.take().unwrap_or_else(|| {
                    Self::close(&mut out, &mut self.text_block);
                    self.open_block(&mut out, json!({ "type": "thinking", "thinking": "" }))
                });
                Self::delta(&mut out, idx, json!({ "type": "signature_delta", "signature": sig }));
                Self::close(&mut out, &mut Some(idx));
            }
            if let Some(txt) = d["content"].as_str().filter(|s| !s.is_empty()) {
                Self::close(&mut out, &mut self.thinking_block);
                let idx = match self.text_block {
                    Some(i) => i,
                    None => {
                        let i = self.open_block(&mut out, json!({ "type": "text", "text": "" }));
                        self.text_block = Some(i);
                        i
                    }
                };
                Self::delta(&mut out, idx, json!({ "type": "text_delta", "text": txt }));
            }
            for tc in d["tool_calls"].as_array().into_iter().flatten() {
                let tc_idx = tc["index"].as_u64().unwrap_or(0) as usize;
                let block_idx = match self.tool_blocks.get(&tc_idx) {
                    Some(&b) => b,
                    None => {
                        Self::close(&mut out, &mut self.thinking_block);
                        Self::close(&mut out, &mut self.text_block);
                        let b = self.open_block(
                            &mut out,
                            json!({
                                "type": "tool_use",
                                "id": tc["id"].as_str().unwrap_or(""),
                                "name": tc["function"]["name"].as_str().unwrap_or(""),
                                "input": {}
                            }),
                        );
                        self.tool_blocks.insert(tc_idx, b);
                        b
                    }
                };
                if let Some(args) = tc["function"]["arguments"].as_str().filter(|s| !s.is_empty()) {
                    Self::delta(&mut out, block_idx, json!({ "type": "input_json_delta", "partial_json": args }));
                }
            }
            if let Some(fr) = ev["choices"][0]["finish_reason"].as_str() {
                self.stop_reason = Some(match fr {
                    "tool_calls" => "tool_use",
                    "length" => "max_tokens",
                    _ => "end_turn",
                });
                self.close_blocks(&mut out);
            }
            if ev["usage"].is_object() {
                self.usage = anthropic_usage(&ev["usage"]);
                if self.stop_reason.is_some() {
                    self.finish_into(&mut out);
                }
            }
        }
        out
    }

    /// The end of a complete answer whose connection broke before `[DONE]`.
    pub fn finish_answered(&mut self) -> Option<String> {
        self.stop_reason?;
        let mut out = String::new();
        self.finish_into(&mut out);
        Some(out)
    }

    fn close_blocks(&mut self, out: &mut String) {
        Self::close(out, &mut self.thinking_block);
        Self::close(out, &mut self.text_block);
        let mut tools: Vec<usize> = self.tool_blocks.drain().map(|(_, block)| block).collect();
        tools.sort_unstable();
        for b in tools {
            out.push_str(&Self::event("content_block_stop", json!({ "type": "content_block_stop", "index": b })));
        }
    }

    fn finish_into(&mut self, out: &mut String) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.ensure_started(out);
        self.close_blocks(out);
        let reason = self.stop_reason.unwrap_or("end_turn");
        out.push_str(&Self::event(
            "message_delta",
            json!({ "type": "message_delta", "delta": { "stop_reason": reason, "stop_sequence": null }, "usage": self.usage }),
        ));
        out.push_str(&Self::event("message_stop", json!({ "type": "message_stop" })));
    }
}
