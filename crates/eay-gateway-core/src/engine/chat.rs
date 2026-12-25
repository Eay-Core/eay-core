use super::delegation::{ClientLeft, TeamRoot};
use super::live::{stream_while_running, LiveReply};
use super::routing::{cool_key, filter_multimodal_targets};
use super::stream::{hold_until_answer, sse_error, sse_frames, HeldReply, UsageGuard};
use super::tool_loop::{ChatCall, ToolLoopEnd};
use super::*;
use crate::providers::find_provider_by_id;
use crate::store::VirtualKeyRecord;
use crate::translate::{aggregate_sse, SseToOpenAi};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

impl GatewayEngine {
    /// The project a request runs in. A key bound to a project always wins, so a key cannot reach
    /// another project by sending a header; otherwise `x-eay-project`, then the session's binding.
    /// The first request that names a project binds its session to it. An unknown id is an error.
    /// A project brings file and terminal tools, so a remote caller only gets the one its key is bound to.
    pub(super) fn resolve_project(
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
        let by_key = from_key.is_some();
        let id = from_key.or(asked).or_else(|| session_storage.and_then(|s| self.store.session_project(s)));
        let Some(id) = id else { return Ok(None) };
        if !by_key && !opts.mcp_allowed {
            return Err(ChatError::Forbidden(
                "Projects need a key linked to the project, or admin access (`x-admin-token`, or a local request when no admin token is set)"
                    .into(),
            ));
        }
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
        body: Value,
        opts: ChatOptions,
    ) -> Result<ChatReply, ChatError> {
        if opts.after_native.is_none() {
            self.admit_rate(key.as_ref())?;
        }
        if body["stream"] != true {
            return self.clone().run_chat(key, body, opts, None).await;
        }
        let (tx, live) = tokio::sync::mpsc::unbounded_channel();
        let run = Box::pin(self.clone().run_chat(key, body, opts, Some(LiveReply::new(tx))));
        stream_while_running(run, live).await
    }

    /// One chat request from preparation to its reply. `live` receives assistant text while tool
    /// rounds are still running.
    async fn run_chat(
        self,
        key: Option<VirtualKeyRecord>,
        mut body: Value,
        opts: ChatOptions,
        live: Option<LiveReply>,
    ) -> Result<ChatReply, ChatError> {
        let mut prep = self.prepare_chat(key.as_ref(), &mut body, &opts)?;

        let run_id = opts.run_id.clone().unwrap_or_else(|| format!("req_{}", uuid::Uuid::new_v4().simple()));
        prep.usage_tags.run = Some(opts.usage_run.clone().unwrap_or_else(|| run_id.clone()));
        // A subagent's events point at the run that started it. A client request points at its session.
        let parent_id = self.activity.get_run(&run_id).and_then(|r| r.parent_id).or_else(|| opts.session_id.clone());
        // Declared before `team`, so it is dropped after it and sees what `team` cancelled.
        let mut client = ClientLeft {
            activity: self.activity.clone(),
            id: run_id.clone(),
            parent_id: parent_id.clone(),
            agent: prep.agent_label.clone(),
            ended: false,
        };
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
        let call = ChatCall { key: key.as_ref(), opts: &opts, prep: &prep, run_id, parent_id };
        let reply = self.answer(&call, body, &mut team, live, caller_stream).await;
        client.ended = true;
        reply
    }

    async fn answer(
        &self,
        call: &ChatCall<'_>,
        mut body: Value,
        team: &mut TeamRoot,
        mut live: Option<LiveReply>,
        caller_stream: bool,
    ) -> Result<ChatReply, ChatError> {
        let mut plan = self.plan_tools(call, &body).await;
        // After planning: words in the note must not decide which tools are offered.
        if let Some(note) = &call.prep.cortex_note {
            let note = if call.opts.redact_secrets { guardrails::redact_text(note) } else { note.clone() };
            super::prepare::add_to_newest_user_message(&mut body, &note);
        }
        if !plan.tools.is_empty() {
            body["tools"] = Value::Array(std::mem::take(&mut plan.tools));
            body["stream"] = json!(false);
            match self.run_tool_loop(call, &plan, &mut body, team, live.as_mut()).await? {
                ToolLoopEnd::Answered(reply) => return Ok(reply),
                ToolLoopEnd::Paused(reason) => {
                    Self::disable_tools_for_wrap_up(&mut body, reason, caller_stream);
                    if let Some(live) = &live {
                        live.separate();
                    }
                }
            }
        }
        self.finish_chat(call, &body, team).await
    }

    pub(super) fn append_session_turn(&self, sid: &str, incoming_turns: &[Value], reply_json: &Value) {
        let mut turn: Vec<Value> = Vec::new();
        // A cache marker belongs to the request that sent it; replayed ones would exceed Claude's limit.
        turn.extend(incoming_turns.iter().cloned().map(|mut m| {
            crate::translate::strip_cache_markers(&mut m);
            m
        }));
        if let Some(assistant_msg) = reply_json.get("choices").and_then(|c| c.get(0)).and_then(|c| c.get("message")) {
            // Memory keeps what was said, not the model's private reasoning (it is large and
            // some providers reject it in later turns).
            let mut m = assistant_msg.clone();
            if let Some(o) = m.as_object_mut() {
                o.remove("reasoning_content");
                o.remove("thinking_blocks");
            }
            turn.push(m);
        }
        if let Err(e) = self.store.save_session_turn(sid, |stored| history::stored_before(stored, incoming_turns), &turn) {
            tracing::warn!("[sessions] could not save a turn: {e}");
        }
        // Hybrid Dual-Store: auto-flush turn transcript to <project.root>/.eay/sessions/<session_id>.md/.json
        if let Some(project_id) = self.store.session_project(sid) {
            if let Some(project) = self.store.get_project(&project_id) {
                if let Some(root_str) = project.root {
                    let root_path = std::path::Path::new(&root_str);
                    if root_path.is_dir() {
                        let _ = crate::workspace::ensure_project_footprint(root_path, &project.name);
                        let hist = self.store.get_session_messages(sid);
                        let title = self.store.session_title(sid);
                        let team = self.store.session_team(sid);
                        let _ = crate::workspace::flush_session_to_disk(root_path, sid, title.as_deref(), team.as_deref(), &hist);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_chat_turn(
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
        tried: &[String],
        mut live: Option<&mut LiveReply>,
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
        // An empty 200 (reasoning, no text) does not skip the bucket: the next model on that provider still runs.
        let mut skipped_buckets: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut last_empty: Option<Vec<u8>> = None;

        for (target, acc) in self.plan_attempts(&targets, &settings) {
            if !self.store.is_provider_enabled(&target.provider) {
                continue;
            }
            let cool = cool_key(&target, acc.as_ref());
            if skipped_buckets.contains(&cool) || tried.contains(&super::native::attempt_id(&target, acc.as_ref())) {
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
                tracing::warn!("[chat] {last_error}");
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
            let committed = Arc::new(AtomicBool::new(false));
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
                streaming: wants_stream || live.is_some(),
                committed: committed.clone(),
            };
            let frames = sse_frames(upstream, tr.clone(), guard);
            // A 200 with only reasoning is not an answer. Hold frames until text or a tool call
            // shows up so failover can still try the next model. The client has not been sent anything yet.
            let held = match hold_until_answer(frames).await {
                Ok(h) => h,
                Err(e) => {
                    last_error = format!("{target_pub}: {e}");
                    self.activity.emit_phase(
                        run_id,
                        parent_id,
                        agent_label,
                        "failover",
                        format!("Failover from {target_pub}: {last_error}"),
                        Some(&target_pub),
                        None,
                    );
                    if no_failover {
                        break;
                    }
                    continue;
                }
            };
            match held {
                HeldReply::Empty(bytes) => {
                    last_error = format!("{target_pub} finished with no answer");
                    if no_failover {
                        self.activity.emit_phase(
                            run_id,
                            parent_id,
                            agent_label,
                            "failed",
                            format!("No answer from {target_pub}"),
                            Some(&target_pub),
                            None,
                        );
                        return Ok(replay_held(wants_stream, bytes));
                    }
                    self.activity.emit_phase(
                        run_id,
                        parent_id,
                        agent_label,
                        "failover",
                        format!("No answer from {target_pub}, trying next"),
                        Some(&target_pub),
                        None,
                    );
                    last_empty = Some(bytes);
                    continue;
                }
                HeldReply::Forward(frames) => {
                    committed.store(true, Ordering::Relaxed);
                    if wants_stream {
                        return Ok(ChatReply::Stream(frames));
                    }
                    let mut sse = String::new();
                    let mut frames = frames;
                    while let Some(chunk) = frames.next().await {
                        match chunk {
                            Ok(b) => {
                                let text = String::from_utf8_lossy(&b);
                                if let Some(live) = live.as_deref_mut() {
                                    live.push(&text);
                                }
                                sse.push_str(&text);
                            }
                            Err(e) => return Err(ChatError::BadGateway(e.to_string())),
                        }
                    }
                    drop(frames);
                    if let Some(msg) = sse_error(&sse) {
                        return Err(ChatError::BadGateway(msg));
                    }
                    return Ok(ChatReply::Json(aggregate_sse(&sse)));
                }
            }
        }

        if let Some(bytes) = last_empty {
            return Ok(replay_held(wants_stream, bytes));
        }

        self.activity.emit_phase(run_id, parent_id, agent_label, "failed", format!("Failed: {last_error}"), None, None);
        Err(ChatError::BadGateway(format!("No connected AI provider could respond: {last_error}")))
    }
}

fn replay_held(wants_stream: bool, bytes: Vec<u8>) -> ChatReply {
    if !wants_stream {
        let sse = String::from_utf8_lossy(&bytes).into_owned();
        return ChatReply::Json(aggregate_sse(&sse));
    }
    ChatReply::Stream(futures::stream::once(async move { Ok(Bytes::from(bytes)) }).boxed())
}
