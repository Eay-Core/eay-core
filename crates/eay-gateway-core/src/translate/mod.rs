mod anthropic;
mod codex;
mod commandcode;
mod gemini;
mod media;
mod sse;

#[cfg(test)]
mod tests;

pub use anthropic::{
    accepts_as_is, anthropic_to_openai, bind_thinking, drop_stale_thinking, needs_thinking_binding, openai_completion_to_anthropic,
    openai_to_anthropic, openai_to_claude_oauth, OpenAiToAnthropicSse, CLAUDE_CODE_SYSTEM, THINKING_BINDING_BETA,
};
pub use codex::{openai_completion_to_responses, openai_to_codex, responses_to_openai, CodexStreamTranslator, OpenAiToResponsesSse};
pub use commandcode::openai_to_commandcode;
pub use gemini::{antigravity_envelope, openai_to_gemini, sign_function_calls};
pub use media::{detect_media_requirements, normalize_text_documents, MediaRequirements};
pub use sse::{aggregate_sse, SseToOpenAi};

use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

/// Drops fields only the gateway adds (Claude thinking replay) and Claude cache markers before a body is
/// sent as-is to an OpenAI-compatible upstream; strict providers reject unknown fields. Other client
/// fields are kept.
pub fn strip_gateway_fields(body: &mut Value) {
    if let Some(o) = body.as_object_mut() {
        o.remove("thinking_budget_tokens");
        o.remove("claude_effort");
    }
    for m in body["messages"].as_array_mut().into_iter().flatten() {
        if let Some(o) = m.as_object_mut() {
            o.remove("thinking_blocks");
        }
        strip_cache_markers(m);
    }
    body.get_mut("tools").and_then(|t| t.as_array_mut()).into_iter().flatten().for_each(remove_cache_control);
}

fn remove_cache_control(v: &mut Value) {
    if let Some(o) = v.as_object_mut() {
        o.remove("cache_control");
    }
}

/// Removes Claude cache markers from one OpenAI-style message.
pub fn strip_cache_markers(message: &mut Value) {
    remove_cache_control(message);
    if let Some(o) = message.as_object_mut() {
        o.remove("system_blocks");
    }
    for list in ["content", "tool_calls"] {
        message.get_mut(list).and_then(|l| l.as_array_mut()).into_iter().flatten().for_each(remove_cache_control);
    }
}

/// Returns false for chat models known to reject `reasoning_effort` (e.g. `gpt-4.1`, `gpt-4o`,
/// `gpt-4-turbo`, `gpt-3.5`, `claude-3-5-*`, `gemini-1.5-*`).
pub fn model_supports_reasoning_effort(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    let base = m.rsplit('/').next().unwrap_or(&m);
    !(base.starts_with("gpt-4.1")
        || base.starts_with("gpt-4o")
        || base == "gpt-4"
        || base.starts_with("gpt-4-")
        || base.starts_with("gpt-3.5")
        || base.starts_with("claude-3-5-")
        || base.starts_with("claude-3.5-")
        || base.starts_with("claude-3-haiku")
        || base.starts_with("claude-3-sonnet")
        || base.starts_with("claude-3-opus")
        || base.starts_with("gemini-1.5")
        || (base.starts_with("gemini-2.0") && !base.contains("thinking")))
}

/// Strips `reasoning_effort` and `reasoning` when forwarding to a model that does not accept them
/// (prevents HTTP 400 from Copilot/OpenAI on `gpt-4.1`, `gpt-4o`, etc. when Think mode is on).
pub fn strip_unsupported_reasoning(body: &mut Value, model: &str) {
    if model_supports_reasoning_effort(model) {
        return;
    }
    if let Some(o) = body.as_object_mut() {
        o.remove("reasoning_effort");
        o.remove("reasoning");
    }
}

/// Reasoning effort a request asks for, in OpenAI terms (`minimal`/`low`/`medium`/`high`): from
/// `reasoning_effort` or `reasoning.effort`. Anthropic `thinking` is mapped to this when a request
/// enters through `/v1/messages`, so every upstream reads one field.
pub fn reasoning_effort(body: &Value) -> Option<&str> {
    body["reasoning_effort"].as_str().or(body["reasoning"]["effort"].as_str()).filter(|e| !e.is_empty() && *e != "none")
}

/// Anthropic `thinking.budget_tokens` → effort level (and back), using Claude Code's own steps
/// (think ≈ 4k, think hard ≈ 10k, ultrathink ≈ 32k).
pub fn budget_to_effort(budget: u64) -> &'static str {
    match budget {
        0..=2048 => "minimal",
        2049..=6000 => "low",
        6001..=16000 => "medium",
        _ => "high",
    }
}

pub fn effort_to_budget(effort: &str) -> u64 {
    match effort {
        "minimal" => 1024,
        "low" => 4096,
        "medium" => 10_000,
        _ => 32_000,
    }
}

pub(super) fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub(crate) fn extract_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(arr) => {
            let mut out = String::new();
            for part in arr {
                if let Some(txt) = part.get("text").and_then(|t| t.as_str()) {
                    out.push_str(txt);
                }
            }
            out
        }
        _ => String::new(),
    }
}
