use super::activity::ActivityHub;
use crate::store::{GatewayStore, UsageEntry};
use crate::translate::SseToOpenAi;
use bytes::Bytes;
use futures::{stream::BoxStream, StreamExt};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Server-sent `chat.completion.chunk` frames, ending with `data: [DONE]`.
pub type ChatStream = BoxStream<'static, Result<Bytes, std::io::Error>>;

/// First in-band error frame of a translated stream, if any.
pub(super) fn sse_error(sse: &str) -> Option<String> {
    sse.lines()
        .filter_map(|l| l.trim().strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .find_map(|v| v["error"]["message"].as_str().map(String::from))
}

/// Records the request's usage once its response stream is finished or dropped (client disconnect).
pub(super) struct UsageGuard {
    pub(super) store: Arc<GatewayStore>,
    pub(super) tr: Arc<parking_lot::Mutex<SseToOpenAi>>,
    pub(super) activity: ActivityHub,
    pub(super) run_id: String,
    pub(super) parent_id: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) target: String,
    pub(super) key_id: Option<String>,
    pub(super) key_name: String,
    pub(super) provider: String,
    pub(super) account_id: Option<String>,
    pub(super) model: String,
    /// Agent, roster and project written on the usage row. `agent` above is only the activity label.
    pub(super) tags: super::UsageTags,
    pub(super) t0: std::time::Instant,
    pub(super) streaming: bool,
    /// Set once this attempt is the reply we keep. Dropped while false means the body had no answer.
    pub(super) committed: Arc<AtomicBool>,
}

impl Drop for UsageGuard {
    fn drop(&mut self) {
        let (inp, out, cached, cache_write) = {
            let t = self.tr.lock();
            (t.usage.0, t.usage.1, t.cached, t.cache_write)
        };
        let duration_ms = self.t0.elapsed().as_millis() as i64;
        let committed = self.committed.load(Ordering::Relaxed);
        // shortcut: a 200 with no answer and a mid-stream io before any answer share this row.
        // Split them when usage should tell those apart.
        self.store.record_usage(&UsageEntry {
            key_id: self.key_id.as_deref(),
            key_name: Some(&self.key_name),
            provider: Some(&self.provider),
            account_id: self.account_id.as_deref(),
            model: Some(&self.model),
            input_tokens: inp,
            output_tokens: out,
            cached_tokens: cached,
            cache_write_tokens: cache_write,
            duration_ms,
            status: if committed { "success" } else { "empty" },
            status_code: 200,
            error: if committed { None } else { Some("no answer") },
            streaming: self.streaming,
            agent: self.tags.agent.as_deref(),
            team: self.tags.team.as_deref(),
            project: self.tags.project.as_deref(),
            source: self.tags.source.as_deref(),
            app: self.tags.app.as_deref(),
            cortex: self.tags.cortex,
            run: self.tags.run.as_deref(),
            saved_chars: self.tags.saved_chars,
        });
        if let Some(id) = &self.key_id {
            self.store.touch_virtual_key(id, inp, out);
        }
        if !committed {
            return;
        }
        self.activity.emit_with_meta(
            &self.run_id,
            self.parent_id.as_deref(),
            self.agent.as_deref(),
            "completed",
            format!("Completed ({} tokens, {} ms)", inp + out, duration_ms),
            Some(&self.target),
            None,
            Some(super::activity::ActivityMeta { duration_ms: Some(duration_ms), ..Default::default() }),
        );
    }
}

fn emit_stream_activity(frames: &[String], last_phase: &mut String, guard: &UsageGuard) {
    for frame in frames {
        let Some(data) = frame.trim().strip_prefix("data:") else { continue };
        let Ok(ev) = serde_json::from_str::<Value>(data.trim()) else { continue };
        let delta = &ev["choices"][0]["delta"];
        if let Some(tcs) = delta["tool_calls"].as_array() {
            for tc in tcs {
                if let Some(name) = tc["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                    *last_phase = format!("tool:{name}");
                    guard.activity.emit_phase(
                        &guard.run_id,
                        guard.parent_id.as_deref(),
                        guard.agent.as_deref(),
                        "calling_tool",
                        format!("Calling tool `{name}`..."),
                        Some(&guard.target),
                        Some(name),
                    );
                }
            }
        }
        if delta["reasoning_content"].as_str().or_else(|| delta["reasoning"].as_str()).is_some_and(|s| !s.is_empty())
            && *last_phase != "thinking"
        {
            *last_phase = "thinking".into();
            guard.activity.emit_phase(
                &guard.run_id,
                guard.parent_id.as_deref(),
                guard.agent.as_deref(),
                "thinking",
                "Thinking...",
                Some(&guard.target),
                None,
            );
        }
        if delta["content"].as_str().is_some_and(|s| !s.is_empty()) && *last_phase != "generating" {
            *last_phase = "generating".into();
            guard.activity.emit_phase(
                &guard.run_id,
                guard.parent_id.as_deref(),
                guard.agent.as_deref(),
                "generating",
                "Generating response...",
                Some(&guard.target),
                None,
            );
        }
    }
}

/// Reads usage and live activity from a Claude answer that is passed on untouched.
pub(super) struct UsageTap {
    guard: UsageGuard,
    streaming: bool,
    /// The current line of a stream, or all of a plain JSON answer.
    buf: Vec<u8>,
    last_phase: String,
}

impl UsageTap {
    pub(super) fn new(guard: UsageGuard, streaming: bool) -> Self {
        Self { guard, streaming, buf: Vec::new(), last_phase: String::new() }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        while let Some(end) = self.buf.iter().position(|b| *b == b'\n').filter(|_| self.streaming) {
            let line: Vec<u8> = self.buf.drain(..=end).collect();
            if let Some(event) = line.strip_prefix(b"data:").and_then(|d| serde_json::from_slice(d).ok()) {
                self.feed(&event);
            }
        }
    }

    fn feed(&mut self, event: &Value) {
        // An error event reaches the client as it is.
        let frames = self.guard.tr.lock().feed(event).unwrap_or_default();
        emit_stream_activity(&frames, &mut self.last_phase, &self.guard);
    }
}

impl Drop for UsageTap {
    fn drop(&mut self) {
        if let Some(message) = serde_json::from_slice::<Value>(&self.buf).ok().filter(|_| !self.streaming) {
            self.feed(&json!({ "type": "message_delta", "usage": message["usage"] }));
            self.feed(&json!({ "type": "message_start", "message": message }));
        }
    }
}

/// Kiro replies with a binary AWS event stream instead of SSE.
fn kiro_frames(upstream: reqwest::Response, tr: Arc<parking_lot::Mutex<SseToOpenAi>>, guard: UsageGuard, start: String) -> ChatStream {
    let state = Arc::new(parking_lot::Mutex::new(crate::kiro::KiroStream::default()));
    let (tr_end, state_end) = (tr.clone(), state.clone());
    let events = upstream.bytes_stream().map(move |item| {
        let bytes = item.map_err(std::io::Error::other)?;
        let mut t = tr.lock();
        let out = match state.lock().push(&mut t, &bytes) {
            Ok(frames) => frames.concat(),
            Err(e) => format!("data: {}\n\n", json!({ "error": { "message": e } })),
        };
        Ok(Bytes::from(out))
    });
    let tail = futures::stream::once(async move {
        let frames = state_end.lock().finish(&mut tr_end.lock()).concat();
        drop(guard);
        Ok(Bytes::from(frames))
    });
    futures::stream::once(async move { Ok(Bytes::from(start)) }).chain(events).chain(tail).boxed()
}

/// Turns an upstream SSE body into OpenAI chat.completion.chunk frames, ending with [DONE].
pub(super) fn sse_frames(upstream: reqwest::Response, tr: Arc<parking_lot::Mutex<SseToOpenAi>>, guard: UsageGuard) -> ChatStream {
    let start = {
        let t = tr.lock();
        if t.kind_passthrough() {
            String::new()
        } else {
            t.base.start_chunk()
        }
    };
    let tr_end = tr.clone();
    if tr.lock().is_kiro() {
        return kiro_frames(upstream, tr, guard, start);
    }
    let mut buf = String::new();
    let mut last_phase = String::new();
    let guard = Arc::new(parking_lot::Mutex::new(Some(guard)));
    let guard_ev = guard.clone();
    let events = upstream.bytes_stream().map(move |item| {
        let bytes = item.map_err(std::io::Error::other)?;
        buf.push_str(&String::from_utf8_lossy(&bytes));
        let mut out = String::new();
        let mut t = tr.lock();
        // SSE events can span network chunks: only consume complete lines.
        while let Some(i) = buf.find('\n') {
            let line: String = buf.drain(..=i).collect();
            let l = line.trim();
            if let Some(name) = l.strip_prefix("event:") {
                t.sse_event = Some(name.trim().to_string());
            } else if l.is_empty() {
                t.sse_event = None;
            }
            if let Some(data) = l.strip_prefix("data:").or_else(|| t.is_ndjson().then_some(l)) {
                if let Ok(mut ev) = serde_json::from_str::<Value>(data.trim()) {
                    // Trae names its events on the `event:` line, not in the JSON.
                    if let (Some(name), Some(o)) = (t.sse_event.clone(), ev.as_object_mut()) {
                        o.entry("_event").or_insert(json!(name));
                    }
                    match t.feed(&ev) {
                        Ok(frames) => {
                            if let Some(g) = guard_ev.lock().as_ref() {
                                emit_stream_activity(&frames, &mut last_phase, g);
                            }
                            out.extend(frames);
                        }
                        Err(e) => out.push_str(&format!("data: {}\n\n", json!({ "error": { "message": e } }))),
                    }
                }
            }
        }
        Ok(Bytes::from(out))
    });
    let tail = futures::stream::once(async move {
        let frames = tr_end.lock().end().concat();
        drop(guard.lock().take());
        Ok(Bytes::from(frames))
    });
    futures::stream::once(async move { Ok(Bytes::from(start)) }).chain(events).chain(tail).boxed()
}

/// What to do with a translated 200 stream before the client sees it.
pub(super) enum HeldReply {
    /// Assistant text, a tool call, or an in-band error. Prefix bytes are already included.
    Forward(ChatStream),
    /// Stream ended with no assistant text and no tool call.
    Empty(Vec<u8>),
}

/// Reads frames until the attempt is clearly an answer, or until it ends.
/// Reasoning alone does not count: a model can spend the whole output budget there.
pub(super) async fn hold_until_answer(mut frames: ChatStream) -> Result<HeldReply, String> {
    let mut held: Vec<u8> = Vec::new();
    while let Some(chunk) = frames.next().await {
        let bytes = chunk.map_err(|e| e.to_string())?;
        held.extend_from_slice(&bytes);
        let text = String::from_utf8_lossy(&held);
        if sse_error(&text).is_some() || sse_has_answer(&text) {
            let prefix = Bytes::from(held);
            let rest = futures::stream::once(async move { Ok(prefix) }).chain(frames);
            return Ok(HeldReply::Forward(rest.boxed()));
        }
    }
    Ok(HeldReply::Empty(held))
}

fn sse_has_answer(sse: &str) -> bool {
    let mut content = String::new();
    let mut tools = false;
    for line in sse.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else { continue };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(data) else { continue };
        let delta = &ev["choices"][0]["delta"];
        if let Some(t) = delta["content"].as_str() {
            content.push_str(t);
        }
        if delta["tool_calls"].as_array().is_some_and(|a| !a.is_empty()) {
            tools = true;
        }
    }
    tools || content.chars().any(|c| !c.is_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    fn frames(parts: &[&str]) -> ChatStream {
        let owned: Vec<Result<Bytes, std::io::Error>> = parts.iter().map(|s| Ok(Bytes::from((*s).to_string()))).collect();
        stream::iter(owned).boxed()
    }

    fn chunk(delta: Value, finish: Option<&str>) -> String {
        format!("data: {}\n\n", json!({ "choices": [{ "delta": delta, "finish_reason": finish }] }))
    }

    #[tokio::test]
    async fn reasoning_without_text_is_not_an_answer() {
        let sse = frames(&[
            &chunk(json!({ "role": "assistant", "content": "" }), None),
            &chunk(json!({ "reasoning_content": "think hard" }), None),
            &chunk(json!({}), Some("length")),
            "data: [DONE]\n\n",
        ]);
        match hold_until_answer(sse).await.unwrap() {
            HeldReply::Empty(b) => assert!(String::from_utf8_lossy(&b).contains("think hard")),
            HeldReply::Forward(_) => panic!("reasoning-only stream should fail over"),
        }
    }

    #[tokio::test]
    async fn text_after_reasoning_is_forwarded() {
        let sse = frames(&[
            &chunk(json!({ "reasoning_content": "think" }), None),
            &chunk(json!({ "content": "Hello" }), None),
            &chunk(json!({}), Some("stop")),
        ]);
        let HeldReply::Forward(mut s) = hold_until_answer(sse).await.unwrap() else {
            panic!("text should be kept");
        };
        let first = s.next().await.unwrap().unwrap();
        let t = String::from_utf8_lossy(&first);
        assert!(t.contains("think") && t.contains("Hello"), "{t}");
        let rest = s.next().await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&rest).contains("stop"));
    }

    #[tokio::test]
    async fn tool_call_without_text_is_an_answer() {
        let sse = frames(&[&chunk(json!({ "tool_calls": [{ "index": 0, "function": { "name": "bash", "arguments": "" } }] }), None)]);
        assert!(matches!(hold_until_answer(sse).await.unwrap(), HeldReply::Forward(_)));
    }
}
