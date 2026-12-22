//! Live output of the tool loop: assistant text reaches the client while the gateway still runs rounds.

use super::stream::ChatStream;
use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// Forwards assistant text of the tool loop's upstream turns as it arrives. Tool calls are never
/// forwarded from here: the loop decides afterwards whether the gateway or the client runs them.
pub(super) struct LiveReply {
    tx: UnboundedSender<Bytes>,
    /// First forwarded chunk without its choices; every later chunk reuses its id and model.
    head: Option<Value>,
    /// This round's text is being forwarded.
    open: bool,
    /// Reasoning (or blank text) of this round, held until real text shows up.
    pending: Vec<Value>,
}

impl LiveReply {
    pub(super) fn new(tx: UnboundedSender<Bytes>) -> Self {
        Self { tx, head: None, open: false, pending: Vec::new() }
    }

    /// Call before each upstream turn.
    pub(super) fn begin_round(&mut self) {
        self.open = false;
        self.pending.clear();
    }

    /// Takes translated SSE frames of the current turn. Frames are always whole.
    pub(super) fn push(&mut self, frames: &str) {
        for data in frames.lines().filter_map(|l| l.trim().strip_prefix("data:")) {
            let Ok(mut ev) = serde_json::from_str::<Value>(data.trim()) else { continue };
            // The usage chunk has no choices.
            let Some(mut delta) = ev.pointer_mut("/choices/0/delta").map(Value::take) else { continue };
            let Some(fields) = delta.as_object_mut() else { continue };
            fields.remove("tool_calls");
            fields.remove("role");
            fields.retain(|_, v| v.as_str().is_some_and(|s| !s.is_empty()));
            if fields.is_empty() {
                continue;
            }
            if !self.open {
                if delta["content"].as_str().is_none_or(|t| t.trim().is_empty()) {
                    self.pending.push(delta);
                    continue;
                }
                self.separate();
                self.open = true;
                if self.head.is_none() {
                    self.head =
                        Some(json!({ "id": ev["id"], "object": "chat.completion.chunk", "created": ev["created"], "model": ev["model"] }));
                    self.send(json!({ "role": "assistant", "content": "" }));
                }
                for held in std::mem::take(&mut self.pending) {
                    self.send(held);
                }
            }
            self.send(delta);
        }
    }

    /// Paragraph break between the text of two rounds.
    pub(super) fn separate(&self) {
        if self.head.is_some() {
            self.send(json!({ "content": "\n\n" }));
        }
    }

    /// The accepted reply without what the client already has: tool calls it must run, the finish
    /// reason and the usage.
    pub(super) fn rest_of(&self, reply: &Value) -> Value {
        let mut rest = reply.clone();
        if let Some(head) = &self.head {
            rest["id"] = head["id"].clone();
            rest["created"] = head["created"].clone();
            rest["model"] = head["model"].clone();
        }
        if self.open {
            if let Some(m) = rest.pointer_mut("/choices/0/message").and_then(|m| m.as_object_mut()) {
                m.remove("content");
                m.remove("reasoning_content");
            }
        }
        rest
    }

    fn send(&self, delta: Value) {
        let Some(mut chunk) = self.head.clone() else { return };
        chunk["choices"] = json!([{ "index": 0, "delta": delta, "finish_reason": null }]);
        // The receiver is gone only when the client is, and then this whole run is being dropped.
        let _ = self.tx.send(Bytes::from(format!("data: {chunk}\n\n")));
    }
}

type Run = futures::future::BoxFuture<'static, Result<ChatReply, ChatError>>;

/// Drives `run` until it ends or forwards its first text. Until then a failure is still an ordinary
/// error with its own status. Afterwards the returned stream keeps driving `run`, so a client that
/// disconnects drops it, and a slow client slows it down.
pub(super) async fn stream_while_running(mut run: Run, mut live: UnboundedReceiver<Bytes>) -> Result<ChatReply, ChatError> {
    let (first, end) = next(&mut run, &mut live).await;
    let running = match end {
        Some(result) if first.is_empty() => return result,
        Some(result) => return Ok(ChatReply::Stream(frames(first).chain(ending(result)).boxed())),
        None => Some((run, live)),
    };
    let rest = futures::stream::unfold(running, |state| async move {
        let (mut run, mut live) = state?;
        let (text, end) = next(&mut run, &mut live).await;
        Some(match end {
            Some(result) => (frames(text).chain(ending(result)).boxed(), None),
            None => (frames(text), Some((run, live))),
        })
    });
    Ok(ChatReply::Stream(frames(first).chain(rest.flatten()).boxed()))
}

/// Forwarded frames that are ready, and the result once the run is over.
async fn next(run: &mut Run, live: &mut UnboundedReceiver<Bytes>) -> (Vec<Bytes>, Option<Result<ChatReply, ChatError>>) {
    tokio::select! {
        biased;
        Some(frame) = live.recv() => (vec![frame], None),
        result = run => {
            let mut left = Vec::new();
            while let Ok(frame) = live.try_recv() {
                left.push(frame);
            }
            (left, Some(result))
        }
    }
}

fn frames(list: Vec<Bytes>) -> ChatStream {
    futures::stream::iter(list.into_iter().map(Ok)).boxed()
}

fn ending(result: Result<ChatReply, ChatError>) -> ChatStream {
    match result {
        Ok(ChatReply::Stream(rest)) => rest,
        Ok(ChatReply::Json(reply)) => match json_reply_to_sse(&reply) {
            ChatReply::Stream(rest) => rest,
            ChatReply::Json(_) => frames(vec![]),
        },
        // Too late for an HTTP status; report it in the stream like an upstream error.
        Err(e) => {
            let error = json!({ "error": { "message": e.message() } });
            frames(vec![Bytes::from(format!("data: {error}\n\ndata: [DONE]\n\n"))])
        }
    }
}
