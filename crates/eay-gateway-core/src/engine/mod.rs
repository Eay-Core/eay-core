mod activity;
mod chat;
mod delegation;
mod error;
mod guardrails;
mod history;
mod live;
mod native;
mod policy;
mod prepare;
mod reply;
mod routing;
mod state;
mod stream;
mod tool_loop;
mod tools;
mod upstream;

pub use activity::{build_tool_activity_meta, ActivityEvent, ActivityHub, ActivityMeta, PendingApproval, SubagentRun};
pub use error::ChatError;
pub use guardrails::redact_text;
pub use native::{NativeReply, NativeRequest};
pub use state::{build_gateway_providers, get_oauth_accounts_state};
pub use stream::ChatStream;
pub use tools::{DELEGATE_TOOL, MAX_DELEGATE_DEPTH, SAY_TOOL};

use self::delegation::{roster_agents, TeamRoot};
use self::policy::{clip_chars, combine_policies, delegation_limit, merge_mcp};
use self::tools::{ask_user_tool, delegate_tool_schema, say_tool_schema, split_model_and_skills, ASK_USER_TOOL};

#[derive(Default, Clone)]
pub struct ChatOptions {
    pub skills: Vec<String>,
    pub session_id: Option<String>,
    pub max_context_chars: usize,
    /// `x-eay-redact`: mask known key patterns in messages and tool results sent upstream. Inherited by subagents.
    pub redact_secrets: bool,
    pub mcp_servers: Vec<String>,
    /// The caller may use what this machine offers: local MCP servers, any project, the assistant,
    /// the skill library and GitHub (an admin caller, or a parent run that was one). When false, an
    /// agent's own MCP list is ignored and only the project the key is bound to can be used.
    pub mcp_allowed: bool,
    pub run_id: Option<String>,
    pub agent_label: Option<String>,
    /// Policy inherited from the agent that started this run (a subagent may never get more
    /// than its parent). Applied on top of the agent's and key's own policies.
    pub inherited_policy: Option<crate::mcp::ToolPolicy>,
    /// How many levels of `delegate` led to this run (0 = a request from a client).
    pub depth: u32,
    /// Saved roster from `x-eay-team`. Loaded once on the client request.
    pub team: Option<String>,
    /// Member names once the roster is loaded. `None` means no roster, so every saved agent is offered.
    /// A child run carries this so it cannot delegate outside the roster.
    pub team_members: Option<Vec<String>>,
    /// Project from `x-eay-project` (id `prj_…`). A key bound to a project overrides it; a child run
    /// inherits its parent's.
    pub project: Option<String>,
    /// Optional working directory override (e.g. an isolated `.eay/worktrees/<KEY>` path for a ticket run).
    /// Inherited by delegated subagents so all file/git/shell tools stay confined to the worktree.
    pub project_root_override: Option<String>,
    /// When true (`x-eay-no-failover: true`), stop immediately on the first upstream failure instead
    /// of falling back to another model/provider. Useful for honest benchmarking & battle arenas.
    pub no_failover: bool,
    /// Optional caller tag from `x-eay-source` (e.g. "workspace", "battle", "benchmark").
    pub source: Option<String>,
    /// App that sent the request, for usage reports only. Inherited by subagents.
    pub app: Option<String>,
    /// When true (`x-eay-web-search: true`), attach built-in `eay_web` (`web_search` & `web_fetch`) tools.
    pub web_search: bool,
    /// `x-eay-web-search: deep`: web search plus a research protocol (several queries, several
    /// sources read in full, cited report). Implies `web_search`.
    pub deep_research: bool,
    /// `x-eay-cortex: off`: run this session without Project Cortex (no Core block, no `cortex_*`
    /// tools). Inherited by subagents. Such sessions are the baseline for savings comparisons.
    pub cortex_off: bool,
    /// Shorten command output in tool results; None follows the gateway setting.
    pub token_saver: Option<bool>,
    /// Run that a subagent's usage belongs to; None for a request of its own.
    pub usage_run: Option<String>,
    /// Characters the token saver already took out of this request.
    pub saved_chars: Option<usize>,
    /// Set by `native_messages` when it hands the request on: the attempts it made. The request has then
    /// already been counted against the key's rate limit.
    pub after_native: Option<Vec<String>>,
}

/// Who a usage row is billed to. Cloned into stream guards, so it owns its strings.
#[derive(Debug, Clone, Default)]
pub(crate) struct UsageTags {
    /// Saved agent that spoke, or a worker's role. Empty for a raw model call.
    pub agent: Option<String>,
    /// Roster id (`tm_…`).
    pub team: Option<String>,
    /// Project id (`prj_…`).
    pub project: Option<String>,
    /// Caller tag from `x-eay-source`.
    pub source: Option<String>,
    /// App that sent the request.
    pub app: Option<String>,
    /// Project Cortex on/off for this run; `None` when there is no project folder.
    pub cortex: Option<bool>,
    /// Client request this belongs to; its subagents have the same one.
    pub run: Option<String>,
    /// Characters the token saver took out of the request.
    pub saved_chars: usize,
}

use self::stream::sse_error;
use crate::store::{GatewayStore, VirtualKeyRecord};
use crate::translate::{aggregate_sse, detect_media_requirements, normalize_text_documents};
use bytes::Bytes;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// What a chat request produced; the HTTP layer turns this into a response.
pub enum ChatReply {
    /// `stream: true`: OpenAI-style SSE frames.
    Stream(ChatStream),
    /// `stream: false`: one `chat.completion` object.
    Json(Value),
}

/// Raw HTTP reply for OpenAI-compatible passthrough endpoints (images, audio, etc.).
pub struct PassthroughReply {
    pub status: u16,
    pub content_type: String,
    pub body: Bytes,
}

/// Request payload for an OpenAI-compatible passthrough endpoint.
pub enum PassthroughPayload {
    Json(Value),
    Raw { content_type: String, body: Bytes },
}

/// Longest silence allowed from an upstream (reasoning models can think quietly for a while).
const UPSTREAM_IDLE_SECS: u64 = 300;

type McpToolsEntry = (std::time::Instant, Vec<Value>, crate::mcp::McpToolIndex);

#[derive(Clone)]
pub struct GatewayEngine {
    pub store: Arc<GatewayStore>,
    pub http_client: Client,
    pub oauth: crate::oauth::OAuthManager,
    /// Live usage windows per subscription account, cached briefly.
    pub quotas: crate::quota::QuotaCache,
    /// Real-time activity event bus and subagent run tracker.
    pub activity: ActivityHub,
    /// The user's own Telegram account: sign-in, chat list and clean-up.
    pub telegram: crate::telegram_account::TelegramAccount,
    /// Round-robin cursor per provider.
    rr: Arc<parking_lot::Mutex<HashMap<String, usize>>>,
    /// fill_first: the account that last succeeded, per provider.
    sticky: Arc<parking_lot::Mutex<HashMap<String, String>>>,
    /// MCP `tools/list` per server, keyed by name+updated_at so an edit invalidates it.
    mcp_tools: Arc<parking_lot::Mutex<HashMap<String, McpToolsEntry>>>,
    /// In-flight request count per virtual key, for `max_concurrent`.
    inflight: Arc<parking_lot::Mutex<HashMap<String, i64>>>,
    /// The Core each session started with, by session and project folder.
    cortex_cores: Arc<parking_lot::Mutex<HashMap<(String, String), prepare::SessionCore>>>,
}

/// Held for the life of one request (including its streamed body); frees the key's slot on drop.
pub struct InflightGuard {
    map: Arc<parking_lot::Mutex<HashMap<String, i64>>>,
    key_id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut m = self.map.lock();
        if let Some(n) = m.get_mut(&self.key_id) {
            *n -= 1;
            if *n <= 0 {
                m.remove(&self.key_id);
            }
        }
    }
}

impl GatewayEngine {
    pub fn new(store: GatewayStore) -> Self {
        Self {
            store: Arc::new(store),
            // Meta (Muse) answers UA-less requests with a 302 to a login page
            // connect_timeout: a dead host fails over fast. read_timeout resets on every chunk, so long
            // generations keep going but an upstream that goes silent mid-stream is cut off.
            http_client: Client::builder()
                .user_agent(concat!("eay-gateway/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(UPSTREAM_IDLE_SECS))
                .build()
                .unwrap_or_default(),
            oauth: crate::oauth::OAuthManager::new(),
            quotas: Default::default(),
            activity: ActivityHub::default(),
            telegram: Default::default(),
            rr: Default::default(),
            sticky: Default::default(),
            mcp_tools: Default::default(),
            inflight: Default::default(),
            cortex_cores: Default::default(),
        }
    }

    /// Admits one client request under the key's `rate_limit_per_min`.
    /// Counted once per client request (failover / tool rounds do not consume); persisted in SQLite.
    pub fn admit_rate(&self, key: Option<&VirtualKeyRecord>) -> Result<(), ChatError> {
        let Some(k) = key else { return Ok(()) };
        let Some(limit) = k.rate_limit_per_min.filter(|l| *l > 0) else { return Ok(()) };
        if !self.store.admit_rate_limit(&k.id, limit) {
            return Err(ChatError::RateLimited(format!("Rate limit of {limit} requests/min reached for key '{}'", k.name)));
        }
        Ok(())
    }

    /// Takes one of the key's concurrent-request slots, or None when all are busy.
    pub fn try_acquire_inflight(&self, key: &VirtualKeyRecord) -> Option<InflightGuard> {
        let mut m = self.inflight.lock();
        let n = m.entry(key.id.clone()).or_insert(0);
        if key.max_concurrent.is_some_and(|max| max > 0 && *n >= max) {
            return None;
        }
        *n += 1;
        Some(InflightGuard { map: self.inflight.clone(), key_id: key.id.clone() })
    }
}

/// Stable UUID-shaped id from a seed (Command Code groups requests by thread).
fn commandcode_thread_id(seed: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = hex::encode(Sha256::digest(seed.as_bytes()));
    format!("{}-{}-4{}-a{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

fn json_reply_to_sse(reply: &Value) -> ChatReply {
    let id = reply["id"].clone();
    let created = reply["created"].clone();
    let model = reply["model"].clone();
    let msg = &reply["choices"][0]["message"];
    let finish = reply["choices"][0]["finish_reason"].clone();
    let mut delta = json!({ "role": "assistant" });
    if let Some(r) = msg.get("reasoning_content").or_else(|| msg.get("reasoning")).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
        delta["reasoning_content"] = r.clone();
    }
    if let Some(c) = msg.get("content").filter(|v| !v.is_null()) {
        delta["content"] = c.clone();
    }
    if let Some(tc) = msg.get("tool_calls").filter(|v| !v.is_null()) {
        delta["tool_calls"] = tc.clone();
    }
    let chunk1 = format!(
        "data: {}\n\n",
        json!({ "id": id, "object": "chat.completion.chunk", "created": created, "model": model, "choices": [{ "index": 0, "delta": delta, "finish_reason": null }] })
    );
    let mut final_chunk = json!({ "id": id, "object": "chat.completion.chunk", "created": created, "model": model, "choices": [{ "index": 0, "delta": {}, "finish_reason": finish }] });
    if let Some(usage) = reply.get("usage").filter(|v| !v.is_null()) {
        final_chunk["usage"] = usage.clone();
    }
    let chunk2 = format!("data: {final_chunk}\n\ndata: [DONE]\n\n");
    ChatReply::Stream(futures::stream::iter(vec![Ok(Bytes::from(chunk1)), Ok(Bytes::from(chunk2))]).boxed())
}

/// A failed or empty stream must not leave a dangling user turn in the session.
fn session_reply_has_content(reply: &Value) -> bool {
    let m = &reply["choices"][0]["message"];
    m["content"].as_str().is_some_and(|c| !c.is_empty()) || m["tool_calls"].as_array().is_some_and(|t| !t.is_empty())
}

/// Storage id for a caller's session: `key:<key-id>:<sid>` for virtual keys, `local:<sid>` otherwise.
pub fn session_storage_id(key: Option<&VirtualKeyRecord>, sid: &str) -> String {
    match key {
        Some(k) => format!("key:{}:{sid}", k.id),
        None => format!("local:{sid}"),
    }
}

#[cfg(test)]
mod tests;
