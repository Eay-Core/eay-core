mod activity;
mod delegation;
mod error;
mod guardrails;
mod policy;
mod prepare;
mod reply;
mod routing;
mod state;
mod stream;
mod tool_loop;
mod tools;

pub use activity::{build_tool_activity_meta, ActivityEvent, ActivityHub, ActivityMeta, SubagentRun};
pub use error::ChatError;
pub use state::{build_gateway_providers, get_oauth_accounts_state};
pub use stream::ChatStream;
pub use tools::{DELEGATE_TOOL, MAX_DELEGATE_DEPTH, SAY_TOOL};

use self::delegation::{roster_agents, TeamRoot};
use self::policy::{clip_chars, combine_policies, delegation_limit, merge_mcp};
use self::tool_loop::{ChatCall, ToolLoopEnd};
use self::tools::{
    ask_user_tool, delegate_tool_schema, say_tool_schema, skill_tools, split_model_and_skills, ASK_USER_TOOL, SKILLS_SERVER,
};

#[derive(Default, Clone)]
pub struct ChatOptions {
    pub skills: Vec<String>,
    pub session_id: Option<String>,
    pub max_context_chars: usize,
    pub redact_secrets: bool,
    pub mcp_servers: Vec<String>,
    /// The caller may start local MCP servers (a loopback request, or a parent run that could).
    /// An agent's own MCP list is ignored when this is false, so a remote key cannot start a process.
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
    /// When true (`x-eay-web-search: true`), attach built-in `eay_web` (`web_search` & `web_fetch`) tools.
    pub web_search: bool,
    /// `x-eay-web-search: deep`: web search plus a research protocol (several queries, several
    /// sources read in full, cited report). Implies `web_search`.
    pub deep_research: bool,
    /// `x-eay-cortex: off`: run this session without Project Cortex (no Core block, no `cortex_*`
    /// tools). Inherited by subagents. Such sessions are the baseline for savings comparisons.
    pub cortex_off: bool,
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
    /// Project Cortex on/off for this run; `None` when there is no project folder.
    pub cortex: Option<bool>,
}

use self::routing::{cool_key, cooldown_for, filter_multimodal_targets};
use self::stream::{sse_error, sse_frames, UsageGuard};
use crate::providers::{find_provider_by_id, Provider, Target};
use crate::store::{AccountRecord, GatewaySettings, GatewayStore, UsageEntry, VirtualKeyRecord};
use crate::translate::{
    aggregate_sse, detect_media_requirements, normalize_text_documents, openai_to_anthropic, openai_to_commandcode, SseToOpenAi,
};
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
    /// Round-robin cursor per provider.
    rr: Arc<parking_lot::Mutex<HashMap<String, usize>>>,
    /// fill_first: the account that last succeeded, per provider.
    sticky: Arc<parking_lot::Mutex<HashMap<String, String>>>,
    /// MCP `tools/list` per server, keyed by name+updated_at so an edit invalidates it.
    mcp_tools: Arc<parking_lot::Mutex<HashMap<String, McpToolsEntry>>>,
    /// In-flight request count per virtual key, for `max_concurrent`.
    inflight: Arc<parking_lot::Mutex<HashMap<String, i64>>>,
    /// Admission times per virtual key in the last minute, for `rate_limit_per_min`.
    /// Counted once per client request, so failover attempts and MCP rounds do not use up the limit.
    rate_window: Arc<parking_lot::Mutex<HashMap<String, std::collections::VecDeque<std::time::Instant>>>>,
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
            rr: Default::default(),
            sticky: Default::default(),
            mcp_tools: Default::default(),
            inflight: Default::default(),
            rate_window: Default::default(),
        }
    }

    /// Admits one client request under the key's `rate_limit_per_min`.
    /// shortcut: in-memory, so the window resets on restart; persist it if keys need hard guarantees across restarts.
    pub fn admit_rate(&self, key: Option<&VirtualKeyRecord>) -> Result<(), ChatError> {
        let Some(k) = key else { return Ok(()) };
        let Some(limit) = k.rate_limit_per_min.filter(|l| *l > 0) else { return Ok(()) };
        let now = std::time::Instant::now();
        let mut w = self.rate_window.lock();
        let q = w.entry(k.id.clone()).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) >= std::time::Duration::from_secs(60)) {
            q.pop_front();
        }
        if q.len() as i64 >= limit {
            return Err(ChatError::RateLimited(format!("Rate limit of {limit} requests/min reached for key '{}'", k.name)));
        }
        q.push_back(now);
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

    fn check_key_and_resolve(
        &self,
        key: Option<&VirtualKeyRecord>,
        req_model: &str,
    ) -> Result<(Vec<Target>, GatewaySettings, String), ChatError> {
        let key_name = key.map(|k| k.name.clone()).unwrap_or_else(|| "AI Copilot".to_string());
        if let Some(k) = key {
            if let Some(tok_limit) = k.max_tokens_budget.filter(|l| *l > 0) {
                if (k.total_input_tokens + k.total_output_tokens) >= tok_limit {
                    return Err(ChatError::RateLimited(format!("Token budget of {tok_limit} reached for key '{}'", k.name)));
                }
            }
            if let Some(cost_limit) = k.max_cost_usd.filter(|l| *l > 0.0) {
                if self.store.key_total_cost(&k.id) >= cost_limit {
                    return Err(ChatError::RateLimited(format!("Cost budget of ${cost_limit:.4} reached for key '{}'", k.name)));
                }
            }
        }
        let mut targets = self.resolve_targets(req_model);
        if let Some(allowed) = key.and_then(|k| k.allowed_providers.clone()).filter(|a| !a.is_empty()) {
            // Entries may be provider ids ("codex") or aliases ("cx").
            targets.retain(|t| allowed.iter().any(|a| *a == t.provider || t.public().starts_with(&format!("{a}/"))));
            if targets.is_empty() {
                return Err(ChatError::Forbidden(format!("Key '{}' is not allowed to use {req_model}", key_name)));
            }
        }
        Ok((targets, self.store.get_gateway_settings(), key_name))
    }

    fn resolve_apikey_and_base(&self, target: &Target, acc: Option<&AccountRecord>, p: &Provider) -> Option<(Option<String>, String)> {
        let rec = self.store.get_provider_record(&target.provider);
        if rec.as_ref().map(|r| !r.enabled).unwrap_or(false) {
            return None;
        }
        // An extra key (stored as an account) overrides the provider's main key.
        let api_key = match acc {
            Some(a) => a.cred["api_key"].as_str().map(String::from),
            None => self.store.get_provider_key(&target.provider),
        };
        if p.needs_key && api_key.is_none() {
            return None;
        }
        let base = rec.and_then(|r| r.base_url).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| p.base_url.to_string());
        Some((api_key, base.trim_end_matches('/').to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_upstream_error(
        &self,
        upstream: reqwest::Response,
        target: &Target,
        acc: Option<&AccountRecord>,
        cool: &str,
        key: Option<&VirtualKeyRecord>,
        key_name: &str,
        t0: std::time::Instant,
        streaming: bool,
        cooldown_secs: u64,
        tags: &UsageTags,
    ) -> String {
        let status = upstream.status();
        let retry_after = upstream.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok());
        let err_text = upstream.text().await.unwrap_or_default();
        self.store.record_usage(&UsageEntry {
            key_id: key.map(|k| k.id.as_str()),
            key_name: Some(key_name),
            provider: Some(&target.provider),
            account_id: acc.map(|a| a.id.as_str()),
            model: Some(&target.model),
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            duration_ms: t0.elapsed().as_millis() as i64,
            status: "error",
            status_code: i64::from(status.as_u16()),
            error: Some(&err_text),
            streaming,
            agent: tags.agent.as_deref(),
            team: tags.team.as_deref(),
            project: tags.project.as_deref(),
            source: tags.source.as_deref(),
            cortex: tags.cortex,
        });
        let mut msg = format!("{} HTTP {}: {}", target.public(), status, err_text.chars().take(300).collect::<String>());
        if let Some(secs) = cooldown_for(status.as_u16(), retry_after, &err_text, cooldown_secs) {
            self.store.cool_down(cool, secs);
            msg.push_str(&format!(" (cooling {secs}s)"));
        }
        if let Some(a) = acc {
            let _ = self.store.record_account_error(&a.id, Some(&msg));
        }
        msg
    }

    fn build_apikey_chat_request(
        &self,
        p: &Provider,
        base: &str,
        key: Option<String>,
        target: &Target,
        body: &Value,
    ) -> (reqwest::RequestBuilder, &'static str) {
        if p.family == "commandcode" {
            // Same conversation -> same thread, keyed on the first user message.
            let seed = body["messages"]
                .as_array()
                .and_then(|m| m.iter().find(|m| m["role"] == "user"))
                .map(|m| m["content"].to_string())
                .unwrap_or_default();
            let thread = commandcode_thread_id(&seed);
            let r = crate::oauth::commandcode_headers(
                self.http_client.post(format!("{base}/alpha/generate")),
                key.as_deref().unwrap_or(""),
                &thread,
            )
            .json(&openai_to_commandcode(body, &target.model, &thread));
            (r, "commandcode")
        } else if p.family == "openai-responses" {
            // Same wire format as Codex, minus the ChatGPT-specific fields.
            let mut b = crate::translate::openai_to_codex(body, &target.model);
            if let Some(o) = b.as_object_mut() {
                o.remove("store");
                o.remove("include");
            }
            let r = self.http_client.post(format!("{base}/responses")).bearer_auth(key.unwrap_or_default()).json(&b);
            (r, "codex")
        } else if p.family == "anthropic" {
            let mut b = openai_to_anthropic(body, &target.model);
            b["stream"] = json!(true);
            let r = self
                .http_client
                .post(format!("{base}/messages"))
                .header("x-api-key", key.unwrap_or_default())
                .header("anthropic-version", "2023-06-01")
                .json(&b);
            (r, "claude")
        } else {
            let mut b = body.clone();
            crate::translate::strip_gateway_fields(&mut b);
            crate::translate::strip_unsupported_reasoning(&mut b, &target.model);
            b["model"] = json!(target.model);
            b["stream"] = json!(true);
            b["stream_options"] = json!({ "include_usage": true });
            let mut r = self.http_client.post(format!("{base}/chat/completions")).json(&b);
            if let Some(k) = key {
                // Azure's v1 API takes the key in `api-key`, not a bearer token.
                r = if p.id == "azure-openai" { r.header("api-key", k) } else { r.bearer_auth(k) };
            }
            (r, "openai")
        }
    }

    /// Forwards an OpenAI-compatible endpoint (`/images/generations`, `/audio/speech`, `/audio/transcriptions`)
    /// to connected OpenAI-family API-key providers with failover and cooldowns.
    pub async fn passthrough_openai_post(
        &self,
        key: Option<VirtualKeyRecord>,
        path: &str,
        req_model: &str,
        payload: PassthroughPayload,
    ) -> Result<PassthroughReply, ChatError> {
        self.admit_rate(key.as_ref())?;
        let (targets, settings, key_name) = self.check_key_and_resolve(key.as_ref(), req_model)?;
        let mut last_error = format!("no connected OpenAI-compatible provider can serve '{req_model}'");
        // Embeddings, images and audio count toward the key's project too.
        let passthrough_tags = UsageTags { project: key.as_ref().and_then(|k| k.project.clone()), ..Default::default() };

        for (target, acc) in self.plan_attempts(&targets, &settings) {
            if target.kind != "apikey" || !self.store.is_provider_enabled(&target.provider) {
                continue;
            }
            let Some(p) = find_provider_by_id(&target.provider) else { continue };
            if p.family != crate::providers::OPENAI && p.family != crate::providers::MEDIA {
                continue;
            }
            let Some((api_key, base)) = self.resolve_apikey_and_base(&target, acc.as_ref(), p) else {
                continue;
            };

            let cool = cool_key(&target, acc.as_ref());
            let t0 = std::time::Instant::now();
            if crate::media::is_native(p.id) {
                let k = api_key.unwrap_or_default();
                match crate::media::call(&self.http_client, p.id, path, &k, &base, &target.model, &payload).await {
                    Ok((content_type, body)) => {
                        self.store.clear_cooldown(&cool);
                        self.store.record_usage(&UsageEntry {
                            key_id: key.as_ref().map(|k| k.id.as_str()),
                            key_name: Some(&key_name),
                            provider: Some(&target.provider),
                            account_id: acc.as_ref().map(|a| a.id.as_str()),
                            model: Some(&target.model),
                            input_tokens: 0,
                            output_tokens: 0,
                            cached_tokens: 0,
                            duration_ms: t0.elapsed().as_millis() as i64,
                            status: "ok",
                            status_code: 200,
                            error: None,
                            streaming: false,
                            agent: None,
                            team: None,
                            project: passthrough_tags.project.as_deref(),
                            source: None,
                            cortex: None,
                        });
                        return Ok(PassthroughReply { status: 200, content_type, body });
                    }
                    Err(e) => {
                        last_error = format!("{}: {e}", target.public());
                        continue;
                    }
                }
            }
            let mut req = self.http_client.post(format!("{base}/{path}"));
            if let Some(k) = api_key {
                req = if p.id == "azure-openai" { req.header("api-key", k) } else { req.bearer_auth(k) };
            }
            req = match &payload {
                PassthroughPayload::Json(v) => {
                    let mut b = v.clone();
                    b["model"] = json!(target.model);
                    req.json(&b)
                }
                PassthroughPayload::Raw { content_type, body } => req.header("content-type", content_type).body(body.clone()),
            };

            let upstream = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    last_error = format!("{}: {e}", target.public());
                    continue;
                }
            };
            let status = upstream.status();
            if !status.is_success() {
                last_error = self
                    .handle_upstream_error(
                        upstream,
                        &target,
                        acc.as_ref(),
                        &cool,
                        key.as_ref(),
                        &key_name,
                        t0,
                        false,
                        settings.cooldown_secs,
                        &passthrough_tags,
                    )
                    .await;
                continue;
            }
            self.store.clear_cooldown(&cool);
            if let Some(a) = &acc {
                let _ = self.store.record_account_error(&a.id, None);
                self.sticky.lock().insert(target.provider.clone(), a.id.clone());
            }
            let content_type =
                upstream.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/json").to_string();
            let resp_bytes = upstream.bytes().await.map_err(|e| ChatError::BadGateway(e.to_string()))?;
            self.store.record_usage(&UsageEntry {
                key_id: key.as_ref().map(|k| k.id.as_str()),
                key_name: Some(&key_name),
                provider: Some(&target.provider),
                account_id: acc.as_ref().map(|a| a.id.as_str()),
                model: Some(&target.model),
                input_tokens: 0,
                output_tokens: 0,
                cached_tokens: 0,
                duration_ms: t0.elapsed().as_millis() as i64,
                status: "ok",
                status_code: i64::from(status.as_u16()),
                error: None,
                streaming: false,
                agent: None,
                team: None,
                project: passthrough_tags.project.as_deref(),
                source: None,
                cortex: None,
            });
            return Ok(PassthroughReply { status: status.as_u16(), content_type, body: resp_bytes });
        }

        Err(ChatError::BadGateway(format!("No connected AI provider could respond: {last_error}")))
    }

    /// The project a request runs in. A key bound to a project always wins, so a key cannot reach
    /// another project by sending a header; otherwise `x-eay-project`, then the session's binding.
    /// The first request that names a project binds its session to it. An unknown id is an error.
    fn resolve_project(
        &self,
        key: Option<&VirtualKeyRecord>,
        opts: &ChatOptions,
        session_storage: Option<&str>,
    ) -> Result<Option<crate::store::ProjectRecord>, ChatError> {
        let from_key = key.and_then(|k| k.project.clone());
        let asked = opts.project.clone().filter(|p| !p.is_empty());
        if let (Some(bound), Some(asked)) = (&from_key, &asked) {
            if bound != asked {
                return Err(ChatError::Forbidden(format!("This key belongs to project {bound}, not {asked}")));
            }
        }
        let id = from_key.or(asked).or_else(|| session_storage.and_then(|s| self.store.session_project(s)));
        let Some(id) = id else { return Ok(None) };
        let project = self.store.get_project(&id).ok_or_else(|| ChatError::NotFound(format!("Project '{id}' not found")))?;
        if let Some(sid) = session_storage {
            match self.store.session_project(sid) {
                Some(bound) if bound != project.id => {
                    return Err(ChatError::Conflict(format!("Session belongs to project {bound}; start a new session for {}", project.id)));
                }
                Some(_) => {}
                None => self.store.set_session_project(sid, &project.id).map_err(ChatError::BadRequest)?,
            }
        }
        Ok(Some(project))
    }

    /// Routes one OpenAI-style chat request across the resolved targets, failing over on errors.
    /// `key` is the caller's virtual key, if it presented one.
    pub async fn chat_completions(&self, key: Option<VirtualKeyRecord>, body: Value) -> Result<ChatReply, ChatError> {
        self.chat_completions_with_options(key, body, ChatOptions::default()).await
    }

    /// Routes one OpenAI-style chat request, injecting any active Context/Skills from the
    /// virtual key, `header_skills` (`x-eay-skills`), or `+skill` model suffix.
    pub async fn chat_completions_with_skills(
        &self,
        key: Option<VirtualKeyRecord>,
        body: Value,
        header_skills: &[String],
    ) -> Result<ChatReply, ChatError> {
        self.chat_completions_with_options(key, body, ChatOptions { skills: header_skills.to_vec(), ..Default::default() }).await
    }

    /// Full chat routing entry point supporting Agent profiles (`agent/<name>`), Skills,
    /// Session memory (`x-eay-session-id`), Context Window Guard, and Secret Redaction.
    pub async fn chat_completions_with_options(
        &self,
        key: Option<VirtualKeyRecord>,
        mut body: Value,
        opts: ChatOptions,
    ) -> Result<ChatReply, ChatError> {
        self.admit_rate(key.as_ref())?;
        let prep = self.prepare_chat(key.as_ref(), &mut body, &opts)?;

        let run_id = opts.run_id.clone().unwrap_or_else(|| format!("req_{}", uuid::Uuid::new_v4().simple()));
        // A subagent's events point at the run that started it. A client request points at its session.
        let parent_id = self.activity.get_run(&run_id).and_then(|r| r.parent_id).or_else(|| opts.session_id.clone());
        let mut team = TeamRoot { engine: self.clone(), id: run_id.clone(), active: false, settled: false };
        self.activity.emit_phase(
            &run_id,
            parent_id.as_deref(),
            prep.agent_label.as_deref(),
            "preparing",
            format!("Preparing request ({})", prep.raw_model),
            None,
            None,
        );
        let caller_stream = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
        let call = ChatCall { key: key.as_ref(), opts: &opts, prep: &prep, run_id, parent_id, caller_stream };

        let mut plan = self.plan_tools(&call, &body).await;
        if !plan.tools.is_empty() {
            body["tools"] = Value::Array(std::mem::take(&mut plan.tools));
            body["stream"] = json!(false);
            match self.run_tool_loop(&call, &plan, &mut body, &mut team).await? {
                ToolLoopEnd::Answered(reply) => return Ok(reply),
                ToolLoopEnd::Paused(reason) => Self::disable_tools_for_wrap_up(&mut body, reason, caller_stream),
            }
        }
        self.finish_chat(&call, &body, &mut team).await
    }

    fn append_session_turn(&self, sid: &str, incoming_turns: &[Value], reply_json: &Value) {
        let mut hist = self.store.get_session_messages(sid);
        hist.extend(incoming_turns.iter().cloned());
        if let Some(assistant_msg) = reply_json.get("choices").and_then(|c| c.get(0)).and_then(|c| c.get("message")) {
            // Memory keeps what was said, not the model's private reasoning (it is large and
            // some providers reject it in later turns).
            let mut m = assistant_msg.clone();
            if let Some(o) = m.as_object_mut() {
                o.remove("reasoning_content");
                o.remove("thinking_blocks");
            }
            hist.push(m);
        }
        let _ = self.store.save_session_messages(sid, &hist);
        // Hybrid Dual-Store: auto-flush turn transcript to <project.root>/.eay/sessions/<session_id>.md/.json
        if let Some(project_id) = self.store.session_project(sid) {
            if let Some(project) = self.store.get_project(&project_id) {
                if let Some(root_str) = project.root {
                    let root_path = std::path::Path::new(&root_str);
                    if root_path.is_dir() {
                        let title = self.store.session_title(sid);
                        let team = self.store.session_team(sid);
                        let _ = crate::workspace::flush_session_to_disk(root_path, sid, title.as_deref(), team.as_deref(), &hist);
                    }
                }
            }
        }
        // Hybrid Dual-Store: auto-flush turn transcript to <project.root>/.eay/sessions/<session_id>.md/.json
        if let Some(project_id) = self.store.session_project(sid) {
            if let Some(project) = self.store.get_project(&project_id) {
                if let Some(root_str) = project.root {
                    let root_path = std::path::Path::new(&root_str);
                    if root_path.is_dir() {
                        let _ = crate::workspace::ensure_project_footprint(root_path, &project.name);
                        let title = self.store.session_title(sid);
                        let team = self.store.session_team(sid);
                        let _ = crate::workspace::flush_session_to_disk(root_path, sid, title.as_deref(), team.as_deref(), &hist);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_chat_turn(
        &self,
        key: Option<&VirtualKeyRecord>,
        body: &Value,
        req_model: &str,
        run_id: &str,
        parent_id: Option<&str>,
        agent_label: Option<&str>,
        media_req: crate::translate::MediaRequirements,
        tags: &UsageTags,
        no_failover: bool,
    ) -> Result<ChatReply, ChatError> {
        let wants_stream = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
        let (mut targets, settings, key_name) = self.check_key_and_resolve(key, req_model)?;
        if media_req.any() && targets.len() > 1 {
            filter_multimodal_targets(&mut targets, media_req);
        }
        let mut last_error = format!("no connected provider can serve '{req_model}'");
        // Skip remaining models on an account/provider bucket once it hits a bucket-wide failure
        // (cooldown/429/quota, 401/402/403 auth/billing, or transport error) during this request
        // so failover reaches healthy downstream providers quickly instead of timing out.
        let mut skipped_buckets: std::collections::HashSet<String> = std::collections::HashSet::new();

        for (target, acc) in self.plan_attempts(&targets, &settings) {
            if !self.store.is_provider_enabled(&target.provider) {
                continue;
            }
            let cool = cool_key(&target, acc.as_ref());
            if skipped_buckets.contains(&cool) {
                continue;
            }
            let target_pub = target.public();
            self.activity.emit_phase(
                run_id,
                parent_id,
                agent_label,
                "routing",
                format!("Routing to {target_pub}..."),
                Some(&target_pub),
                None,
            );
            let t0 = std::time::Instant::now();
            let mut resp = None;
            if let Some(acc) = acc.as_ref().filter(|_| target.kind == "oauth") {
                // One forced refresh + retry when the upstream rejects the token.
                for force in [false, true] {
                    let cred = match crate::oauth::fresh_credential(&self.http_client, &self.store, acc, force).await {
                        Ok(c) => c,
                        Err(e) => {
                            last_error = e.to_string();
                            break;
                        }
                    };
                    let Some((req, kind)) =
                        crate::oauth::subscription_request(&self.http_client, &target.provider, &cred, &target.model, body)
                    else {
                        break;
                    };
                    match req.send().await {
                        Ok(r) if r.status().as_u16() == 401 && !force => {
                            last_error = format!("{}: 401", target.provider);
                            continue;
                        }
                        // Trae: the first call creates a session; the reply streams from a second one.
                        Ok(r) if kind == "trae" && r.status().is_success() => {
                            match crate::oauth::trae::open_events(&self.http_client, &cred, r).await {
                                Ok(ev) => resp = Some((ev, kind)),
                                Err(e) => last_error = e.to_string(),
                            }
                            break;
                        }
                        Ok(r) => {
                            resp = Some((r, kind));
                            break;
                        }
                        Err(e) => {
                            last_error = format!("{}: {e}", target.provider);
                            break;
                        }
                    }
                }
            } else {
                let Some(p) = find_provider_by_id(&target.provider).filter(|p| p.serves_chat()) else { continue };
                let Some((api_key, base)) = self.resolve_apikey_and_base(&target, acc.as_ref(), p) else {
                    continue;
                };
                let (req, kind) = self.build_apikey_chat_request(p, &base, api_key, &target, body);
                match req.header("Accept", "text/event-stream").send().await {
                    Ok(r) => resp = Some((r, kind)),
                    Err(e) => last_error = format!("{}: {e}", target.public()),
                }
            }

            let Some((upstream, kind)) = resp else {
                skipped_buckets.insert(cool.clone());
                if let Some(a) = &acc {
                    let _ = self.store.record_account_error(&a.id, Some(&last_error));
                }
                self.activity.emit_phase(
                    run_id,
                    parent_id,
                    agent_label,
                    "failover",
                    format!("Failover from {}: {last_error}", target.public()),
                    Some(&target_pub),
                    None,
                );
                if no_failover {
                    break;
                }
                continue;
            };
            if !upstream.status().is_success() {
                let status_code = upstream.status().as_u16();
                last_error = self
                    .handle_upstream_error(
                        upstream,
                        &target,
                        acc.as_ref(),
                        &cool,
                        key,
                        &key_name,
                        t0,
                        wants_stream,
                        settings.cooldown_secs,
                        tags,
                    )
                    .await;
                if self.store.cooling_until(&cool).is_some() || matches!(status_code, 401 | 402 | 403 | 429) {
                    skipped_buckets.insert(cool.clone());
                }
                eprintln!("[GATEWAY CHAT] {last_error}");
                self.activity.emit_phase(
                    run_id,
                    parent_id,
                    agent_label,
                    "failover",
                    format!("Failover: {last_error}"),
                    Some(&target_pub),
                    None,
                );
                if no_failover {
                    break;
                }
                continue;
            }
            self.store.clear_cooldown(&cool);
            if let Some(a) = &acc {
                let _ = self.store.record_account_error(&a.id, None);
                self.sticky.lock().insert(target.provider.clone(), a.id.clone());
            }

            self.activity.emit_phase(
                run_id,
                parent_id,
                agent_label,
                "waiting_upstream",
                format!("Streaming from {target_pub}..."),
                Some(&target_pub),
                None,
            );
            let tr = Arc::new(parking_lot::Mutex::new(SseToOpenAi::new(kind, target.public())));
            let guard = UsageGuard {
                store: self.store.clone(),
                tr: tr.clone(),
                activity: self.activity.clone(),
                run_id: run_id.to_string(),
                parent_id: parent_id.map(String::from),
                agent: agent_label.map(String::from),
                target: target_pub.clone(),
                key_id: key.map(|k| k.id.clone()),
                key_name: key_name.clone(),
                provider: target.provider.clone(),
                account_id: acc.as_ref().map(|a| a.id.clone()),
                model: target.model.clone(),
                tags: tags.clone(),
                t0,
                streaming: wants_stream,
            };
            let frames = sse_frames(upstream, tr.clone(), guard);

            if wants_stream {
                return Ok(ChatReply::Stream(frames));
            }
            let mut sse = String::new();
            let mut frames = frames;
            while let Some(chunk) = frames.next().await {
                match chunk {
                    Ok(b) => sse.push_str(&String::from_utf8_lossy(&b)),
                    Err(e) => return Err(ChatError::BadGateway(e.to_string())),
                }
            }
            drop(frames); // records usage before we read it below
            let usage = tr.lock().usage;
            if let Some(msg) = sse_error(&sse) {
                return Err(ChatError::BadGateway(msg));
            }
            let reply_json = aggregate_sse(&sse, usage);
            return Ok(ChatReply::Json(reply_json));
        }

        self.activity.emit_phase(run_id, parent_id, agent_label, "failed", format!("Failed: {last_error}"), None, None);
        Err(ChatError::BadGateway(format!("No connected AI provider could respond: {last_error}")))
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
