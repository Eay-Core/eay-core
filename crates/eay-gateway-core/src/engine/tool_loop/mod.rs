//! The tool loop: offers gateway, MCP, workspace, search and skill tools to the model, then runs
//! the calls it makes round after round until it answers (or a loop guard stops it).

use super::live::LiveReply;
use super::prepare::PreparedChat;
use super::*;

pub(super) mod gating;
use gating::*;

/// Immutable context of one chat request, shared by the tool phases.
pub(super) struct ChatCall<'a> {
    pub(super) key: Option<&'a VirtualKeyRecord>,
    pub(super) opts: &'a ChatOptions,
    pub(super) prep: &'a PreparedChat,
    pub(super) run_id: String,
    pub(super) parent_id: Option<String>,
}

/// Tools offered for one request, plus what is needed to authorise and run the calls the model makes.
pub(super) struct ToolPlan {
    pub(super) tools: Vec<Value>,
    mcp_index: crate::mcp::McpToolIndex,
    mcp_records: Vec<crate::store::McpServerRecord>,
    mcp_servers: Vec<String>,
    policies: [crate::mcp::ToolPolicy; 3],
    child_policy: crate::mcp::ToolPolicy,
    delegate_budget: u32,
}

/// How the tool loop ended.
pub(super) enum ToolLoopEnd {
    /// The model produced its final answer.
    Answered(ChatReply),
    /// A loop guard fired; the caller must ask for a wrap-up turn without tools.
    Paused(&'static str),
}

impl GatewayEngine {
    /// Decides which tools this request may use. `tools` is empty when none apply.
    pub(super) async fn plan_tools(&self, call: &ChatCall<'_>, body: &Value) -> ToolPlan {
        let (key, opts, prep) = (call.key, call.opts, call.prep);
        let agent_tool_policy = &prep.agent_tool_policy;
        let running_agent = &prep.running_agent;
        let team_members = &prep.team_members;
        let project_root = &prep.project_root;
        let effective_web_search = prep.effective_web_search;
        let has_skill_catalog = prep.has_skill_catalog;
        let agent_mcp = &prep.agent_mcp;
        let project_mcp = prep.project_mcp.clone();
        let mut combined_req_mcp = project_mcp;
        for srv in &opts.mcp_servers {
            if !combined_req_mcp.iter().any(|m| m == srv) {
                combined_req_mcp.push(srv.clone());
            }
        }
        let mcp_servers = merge_mcp(&combined_req_mcp, agent_mcp, opts.mcp_allowed);
        let mcp_records = self.resolve_mcp_servers(&mcp_servers);
        // The agent's, the key's and the parent run's tool policies all apply; the strictest wins.
        let key_policy = key.map(|k| k.tool_policy.clone()).unwrap_or_default();
        let inherited = opts.inherited_policy.clone().unwrap_or_default();
        let owned_policies = [agent_tool_policy.clone(), key_policy, inherited];
        let policies = [&owned_policies[0], &owned_policies[1], &owned_policies[2]];
        // `delegate` is offered only when some policy turns it on, never past the depth limit, and a
        // subagent never gets a bigger budget than its parent had.
        let delegate_budget =
            delegation_limit(opts.depth, &owned_policies[0], &owned_policies[1], opts.inherited_policy.as_ref(), running_agent.is_some());
        // A worker can talk to its lead and siblings even when it is not allowed to delegate further.
        let in_team = opts.depth > 0 || delegate_budget > 0;
        let last_user_text = latest_user_text(body);
        let github_connected = crate::github::is_connected(&self.store)
            && (project_root.is_some() || (opts.mcp_allowed && opts.session_id.is_some()))
            && wants_github_tools(&last_user_text, body);
        let telegram_connected = opts.mcp_allowed
            && opts.session_id.is_some()
            && wants_telegram_tools(&last_user_text, body)
            && crate::telegram_account::is_connected(&self.store);
        let has_project_tasks = prep
            .usage_tags
            .project
            .as_deref()
            .is_some_and(|pid| project_root.is_some() || !self.store.list_tasks(pid).unwrap_or_default().is_empty())
            && wants_task_tools(&last_user_text, body, opts.source.as_deref());
        let media_requested = wants_media_tools(&last_user_text, body);
        // What a subagent started here may do: the strictest of everything above, one level deeper.
        let child_policy = combine_policies(&policies);
        let is_assistant = running_agent.as_deref() == Some(crate::control::ASSISTANT_AGENT);
        // Only for runs of an agent, project or session on this machine: a client such as Claude Code
        // that merely mentions skills keeps its own tools, and a remote key cannot edit the library.
        let manage_skills = is_assistant
            || (opts.mcp_allowed
                && (running_agent.is_some() || prep.usage_tags.project.is_some() || prep.session_key.is_some())
                && wants_skill_tools(&last_user_text, body));
        let mut merged_tools: Vec<Value> = Vec::new();
        let mut mcp_index = crate::mcp::McpToolIndex::default();
        if !mcp_records.is_empty()
            || in_team
            || project_root.is_some()
            || effective_web_search
            || has_skill_catalog
            || manage_skills
            || github_connected
            || telegram_connected
            || has_project_tasks
            || media_requested
            || is_assistant
        {
            merged_tools = body.get("tools").and_then(|t| t.as_array()).cloned().unwrap_or_default();
            if in_team {
                merged_tools.push(say_tool_schema());
            }
            if delegate_budget > 0 {
                // Offer saved agents other than the one running now (an agent can still delegate to itself by model).
                let current = running_agent.clone().unwrap_or_default();
                let all: Vec<(String, String)> =
                    self.store.list_agents().into_iter().filter(|a| a.enabled).map(|a| (a.name, a.description)).collect();
                let agents: Vec<(String, String)> = roster_agents(&all, &current, team_members.as_deref()).into_iter().take(12).collect();
                merged_tools.push(delegate_tool_schema(&agents));
            }
            for srv in &mcp_records {
                offer_permitted(self.mcp_tools_cached(srv).await, &policies, &mut merged_tools, &mut mcp_index);
            }
            if project_root.is_some() {
                offer_permitted(crate::workspace::tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if prep.cortex_active {
                offer_permitted(crate::cortex::tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if effective_web_search {
                offer_permitted(crate::search::tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if github_connected {
                offer_permitted(crate::github::tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if telegram_connected {
                offer_permitted(crate::telegram_account::tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if has_project_tasks {
                offer_permitted(crate::store::task_tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if media_requested {
                offer_permitted(crate::media_tools::tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if is_assistant {
                offer_permitted(crate::control::tools(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if manage_skills {
                offer_permitted(crate::skills::tools(), &policies, &mut merged_tools, &mut mcp_index);
            } else if has_skill_catalog {
                offer_permitted(crate::skills::read_tool(), &policies, &mut merged_tools, &mut mcp_index);
            }
            if !merged_tools.is_empty() && opts.depth == 0 && opts.session_id.is_some() {
                merged_tools.push(ask_user_tool());
            }
        }
        ToolPlan { tools: merged_tools, mcp_index, mcp_records, mcp_servers, policies: owned_policies, child_policy, delegate_budget }
    }

    /// Runs tool rounds until the model answers or a loop guard stops it.
    pub(super) async fn run_tool_loop(
        &self,
        call: &ChatCall<'_>,
        plan: &ToolPlan,
        body: &mut Value,
        team: &mut TeamRoot,
        mut live: Option<&mut LiveReply>,
    ) -> Result<ToolLoopEnd, ChatError> {
        let (key, opts, prep) = (call.key, call.opts, call.prep);
        let (run_id, parent_id) = (&call.run_id, &call.parent_id);
        let (req_model, media_req, usage_tags) = (&prep.req_model, prep.media_req, &prep.usage_tags);
        let (agent_label, running_agent, project_root) = (&prep.agent_label, &prep.running_agent, &prep.project_root);
        let (team_members, team_id, session_key) = (&prep.team_members, &prep.team_id, &prep.session_key);
        let (incoming_turns, deep_research) = (&prep.incoming_turns, prep.deep_research);
        let (mcp_index, mcp_records, mcp_servers) = (&plan.mcp_index, &plan.mcp_records, &plan.mcp_servers);
        let policies = [&plan.policies[0], &plan.policies[1], &plan.policies[2]];
        let (delegate_budget, child_policy) = (plan.delegate_budget, &plan.child_policy);
        let mut delegated: u32 = 0;
        const HARD_SAFETY_ROUNDS: usize = 100;
        const MAX_IDENTICAL_ROUNDS: usize = 3;
        const MAX_ERROR_ROUNDS: usize = 4;
        let mut last_round_sig: Option<String> = None;
        let mut repeat_rounds: usize = 0;
        let mut consecutive_error_rounds: usize = 0;
        let mut stop_reason = "maximum safety rounds reached";
        // Deep research: pages actually read, and how often we sent the model back for more.
        let mut pages_read: usize = 0;
        let mut fetch_failures: usize = 0;
        let mut research_nudges: usize = 0;
        // Cortex savings metrics for this run (top-level runs in a project folder only).
        let mut file_reads: i64 = 0;
        let mut cortex_calls: i64 = 0;

        for round in 0..HARD_SAFETY_ROUNDS {
            if round > 0 && round % 4 == 0 {
                guardrails::compact_old_tool_outputs(body);
            }
            // Do not push for more reading when page fetching itself keeps failing.
            let fetch_broken = fetch_failures >= 2 && pages_read == 0;
            let needs_sources = deep_research && !fetch_broken && pages_read < crate::search::DEEP_MIN_SOURCES && research_nudges < 1;
            if let Some(live) = live.as_deref_mut() {
                live.begin_round();
            }
            let ChatReply::Json(reply) = self
                .execute_chat_turn(
                    key,
                    body,
                    req_model,
                    run_id,
                    parent_id.as_deref(),
                    agent_label.as_deref(),
                    media_req,
                    usage_tags,
                    opts.no_failover,
                    opts.after_native.as_deref().unwrap_or_default(),
                    // A draft that may be sent back for more research is not shown.
                    live.as_deref_mut().filter(|_| !needs_sources),
                )
                .await?
            else {
                unreachable!("stream forced false during MCP loop");
            };
            let msg = &reply["choices"][0]["message"];
            let mcp_calls: Vec<Value> = msg["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|tc| {
                    tc["function"]["name"]
                        .as_str()
                        .is_some_and(|n| n == DELEGATE_TOOL || n == SAY_TOOL || n == ASK_USER_TOOL || mcp_index.resolve(n).is_some())
                })
                .cloned()
                .collect();
            if mcp_calls.is_empty() && needs_sources {
                // Answered from snippets or memory: send it back to read sources first.
                research_nudges += 1;
                self.activity.emit_phase(
                    run_id,
                    parent_id.as_deref(),
                    agent_label.as_deref(),
                    "thinking",
                    format!("Deep research: {pages_read}/{} sources read, continuing", crate::search::DEEP_MIN_SOURCES),
                    None,
                    None,
                );
                if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
                    msgs.push(msg.clone());
                    msgs.push(json!({ "role": "user", "content": crate::search::deep_research_nudge(pages_read) }));
                }
                continue;
            }
            if mcp_calls.is_empty() {
                if let (Some(pid), Some(on), 0) = (usage_tags.project.as_deref(), usage_tags.cortex, opts.depth) {
                    let core_tokens = prep.cortex_core_tokens as i64;
                    self.store.record_cortex_run(run_id, pid, on, round as i64 + 1, file_reads, cortex_calls, core_tokens);
                }
                team.settle_json(&reply);
                if let Some(sid) = session_key {
                    self.append_session_turn(sid, incoming_turns, &reply);
                }
                return Ok(ToolLoopEnd::Answered(match &live {
                    Some(live) => json_reply_to_sse(&live.rest_of(&reply)),
                    None => ChatReply::Json(reply),
                }));
            }
            let round_sig: String = mcp_calls
                .iter()
                .map(|tc| {
                    format!("{}:{}", tc["function"]["name"].as_str().unwrap_or(""), tc["function"]["arguments"].as_str().unwrap_or(""))
                })
                .collect::<Vec<_>>()
                .join("|");
            if last_round_sig.as_deref() == Some(round_sig.as_str()) {
                repeat_rounds += 1;
            } else {
                last_round_sig = Some(round_sig);
                repeat_rounds = 1;
            }
            if repeat_rounds >= MAX_IDENTICAL_ROUNDS {
                stop_reason = "repeated identical tool calls detected";
                break;
            }
            let mut round_had_success = false;
            if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
                msgs.push(msg.clone());
                let results_start = msgs.len();
                // Tool messages are text-only in chat/completions; images follow as one user turn.
                let mut tool_images: Vec<Value> = Vec::new();
                // All `eay_delegate` calls in this turn run at the same time (the subagent slot
                // pool still caps how many are active); results keep the model's call order.
                let delegate_calls: Vec<(String, Value)> = mcp_calls
                    .iter()
                    .filter(|tc| tc["function"]["name"] == DELEGATE_TOOL)
                    .map(|tc| {
                        let args = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                        (tc["id"].as_str().unwrap_or("").to_string(), args)
                    })
                    .collect();
                let mut delegate_outputs: HashMap<String, String> = HashMap::new();
                let speaker = agent_label.clone().or_else(|| running_agent.clone()).unwrap_or_else(|| "agent".into());
                let team_root = self.activity.team_root(run_id);
                // Notes go up before workers start, so a note in this same reply is already on the thread.
                for tc in &mcp_calls {
                    if tc["function"]["name"] != SAY_TOOL {
                        continue;
                    }
                    let call_id = tc["id"].as_str().unwrap_or("").to_string();
                    let args: Value = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                    let thread = match args["message"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(message) => self.activity.team_post(&team_root, &speaker, message),
                        None => self.activity.team_post(&team_root, &speaker, ""),
                    };
                    delegate_outputs.insert(call_id, thread);
                }
                let mut runs = Vec::new();
                for (call_id, args) in &delegate_calls {
                    if delegated >= delegate_budget {
                        delegate_outputs.insert(
                            call_id.clone(),
                            format!("Subagent limit reached ({delegate_budget} per request). Do the rest yourself."),
                        );
                        continue;
                    }
                    delegated += 1;
                    let fut = self.run_delegate(
                        key.cloned(),
                        args,
                        req_model,
                        run_id,
                        running_agent.as_deref().or(agent_label.as_deref()),
                        child_policy,
                        opts.depth,
                        mcp_servers,
                        opts.mcp_allowed,
                        team_members.as_deref(),
                        team_id.as_deref(),
                        usage_tags.project.as_deref(),
                        opts.project_root_override.as_deref(),
                        opts.web_search,
                        &opts.skills,
                        opts.cortex_off,
                        opts.redact_secrets,
                        opts.app.as_deref(),
                        usage_tags.run.as_deref(),
                    );
                    runs.push(async move { (call_id.clone(), fut.await) });
                }
                if !runs.is_empty() && self.activity.get_run(run_id).is_none() {
                    let role = running_agent.clone().or_else(|| agent_label.clone()).unwrap_or_else(|| "request".into());
                    let model = running_agent.as_ref().map(|n| format!("agent/{n}")).unwrap_or_else(|| req_model.clone());
                    self.activity.create_run_with(
                        run_id.clone(),
                        opts.session_id.clone(),
                        role.clone(),
                        model,
                        None,
                        key.map(|k| k.id.clone()),
                    );
                    self.activity.emit_phase(run_id, None, Some(&role), "generating", format!("Running {role}"), None, None);
                    team.active = true;
                }
                delegate_outputs.extend(futures::future::join_all(runs).await);
                // Cancelled while the workers ran: do not ask the model for a wrap-up turn.
                if self.activity.get_run(run_id).is_some_and(|r| r.phase == "cancelled") {
                    return Err(ChatError::Conflict("This run was cancelled.".into()));
                }
                for tc in mcp_calls {
                    let call_id = tc["id"].as_str().unwrap_or("");
                    let full_name = tc["function"]["name"].as_str().unwrap_or("");
                    let args: Value = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                    if full_name == DELEGATE_TOOL || full_name == SAY_TOOL {
                        let output = delegate_outputs.remove(call_id).unwrap_or_default();
                        round_had_success = true;
                        msgs.push(json!({ "role": "tool", "tool_call_id": call_id, "content": output }));
                        continue;
                    }
                    if full_name == ASK_USER_TOOL {
                        let questions = args.get("questions").cloned().unwrap_or_else(|| json!([]));
                        let output = match self
                                    .activity
                                    .request_user_answer(run_id, parent_id.as_deref(), agent_label.as_deref(), questions)
                                    .await
                                {
                                    Some(answers) => {
                                        round_had_success = true;
                                        format!("User answered:\n{}", serde_json::to_string_pretty(&answers).unwrap_or_default())
                                    }
                                    None => {
                                        "The user did not answer in time or skipped the interactive prompt. Proceed with sensible defaults or ask briefly in plain text.".into()
                                    }
                                };
                        msgs.push(json!({ "role": "tool", "tool_call_id": call_id, "content": output }));
                        continue;
                    }
                    // Re-check at run time: a model can name a tool it was never offered.
                    let tool_ref = mcp_index.get(full_name).filter(|r| crate::mcp::all_permit(&policies, r)).cloned();
                    let telegram = tool_ref.as_ref().and_then(|r| crate::telegram_account::approval(&self.telegram, r, &args));
                    let approved = match (&tool_ref, &telegram) {
                        (_, Some(Err(_))) => true,
                        (Some(_), Some(Ok(shown))) => {
                            self.activity
                                .request_approval(run_id, parent_id.as_deref(), agent_label.as_deref(), full_name, shown.clone())
                                .await
                        }
                        (Some(r), None)
                            if crate::mcp::any_needs_approval(&policies, r.read_only) || crate::skills::needs_approval(&policies, r) =>
                        {
                            self.activity
                                .request_approval(run_id, parent_id.as_deref(), agent_label.as_deref(), full_name, args.clone())
                                .await
                        }
                        _ => true,
                    };
                    let output = if tool_ref.is_none() {
                        format!("Tool `{full_name}` is not allowed for this agent or key.")
                    } else if let Some(Err(e)) = telegram {
                        // Nothing to approve, so it does not run either.
                        format!("Error: {e}")
                    } else if !approved {
                        format!("The user did not approve running `{full_name}`. Do not retry it; continue without it or ask the user.")
                    } else if let Some((srv_name, tool_name)) = mcp_index.resolve(full_name) {
                        if srv_name == crate::workspace::SERVER && matches!(tool_name, "list_dir" | "find_files" | "read_file" | "grep") {
                            file_reads += 1;
                        } else if srv_name == crate::cortex::CORTEX_SERVER {
                            cortex_calls += 1;
                        }
                        let (mut meta, mut msg_label) = build_tool_activity_meta(full_name, &args);
                        // Distinguish overwriting an existing file ("Edited") vs creating a new file ("Created")
                        if srv_name == crate::workspace::SERVER && tool_name == "write_file" {
                            if let (Some(root), Some(rel)) = (&project_root, args["path"].as_str()) {
                                if std::path::Path::new(root).join(rel).exists() {
                                    meta.action = Some("Edited".to_string());
                                    if msg_label.starts_with("Created ") {
                                        msg_label = msg_label.replacen("Created ", "Edited ", 1);
                                    }
                                }
                            }
                        }
                        let t_tool = std::time::Instant::now();
                        let res = match mcp_records.iter().find(|s| s.name == srv_name) {
                            _ if srv_name == crate::workspace::SERVER => match &project_root {
                                Some(root) => crate::workspace::call(root.clone(), tool_name.to_string(), args).await,
                                None => "This project has no folder.".into(),
                            },
                            _ if srv_name == crate::cortex::CORTEX_SERVER => match &project_root {
                                Some(root) => {
                                    let (root, tool, args) = (std::path::PathBuf::from(root), tool_name.to_string(), args.clone());
                                    tokio::task::spawn_blocking(move || crate::cortex::call_tool(&root, &tool, &args))
                                        .await
                                        .unwrap_or_else(|e| format!("Error: {e}"))
                                }
                                None => "This project has no folder.".into(),
                            },
                            _ if srv_name == crate::search::WEB_SERVER => {
                                let out = crate::search::call_tool(self, tool_name, &args).await;
                                if tool_name == "web_fetch" {
                                    if out.starts_with("Web fetch error") {
                                        fetch_failures += 1;
                                    } else {
                                        pages_read += 1;
                                    }
                                }
                                out
                            }
                            _ if srv_name == crate::github::GITHUB_SERVER => {
                                crate::github::call_tool(&self.store, project_root.as_deref(), tool_name, &args).await
                            }
                            _ if srv_name == crate::telegram_account::SERVER => {
                                crate::telegram_account::call_tool(self, tool_name, &args).await
                            }
                            _ if srv_name == crate::media_tools::MEDIA_SERVER => {
                                crate::media_tools::call_tool(self, key, opts, project_root.as_deref(), tool_name, &args).await
                            }
                            _ if srv_name == crate::store::TASKS_SERVER => match usage_tags.project.as_deref() {
                                Some(pid) => {
                                    crate::store::call_task_tool(&self.store, &self.activity, pid, tool_name, &args, agent_label.as_deref())
                                }
                                None => "No project is attached to this session.".into(),
                            },
                            _ if srv_name == crate::control::SERVER => crate::control::call_tool(self, run_id, tool_name, &args),
                            _ if srv_name == crate::skills::SERVER => crate::skills::call_tool(self, run_id, tool_name, &args).await,
                            Some(srv) => match crate::mcp::call_tool_rich(&self.http_client, srv, tool_name, args).await {
                                Ok(out) => {
                                    tool_images.extend(
                                        out.images.into_iter().map(|url| json!({ "type": "image_url", "image_url": { "url": url } })),
                                    );
                                    out.text
                                }
                                Err(e) => format!("MCP error: {e}"),
                            },
                            None => format!("MCP server '{srv_name}' not active"),
                        };
                        meta.duration_ms = Some(t_tool.elapsed().as_millis() as i64);
                        if tool_name != "update_steps" && !res.trim().is_empty() {
                            let preview: String = res.chars().take(600).collect();
                            meta.output_preview = Some(if res.chars().count() > 600 { format!("{preview}…") } else { preview });
                        }
                        let phase = if tool_name == "update_steps" { "plan_steps" } else { "calling_tool" };
                        self.activity.emit_with_meta(
                            run_id,
                            parent_id.as_deref(),
                            agent_label.as_deref(),
                            phase,
                            msg_label,
                            None,
                            Some(full_name),
                            Some(meta),
                        );
                        res
                    } else {
                        "Unknown MCP tool".into()
                    };
                    let is_err_output =
                        output.starts_with("Error") || output.starts_with("MCP error") || output.starts_with("Unknown MCP tool");
                    if !is_err_output {
                        round_had_success = true;
                    }
                    msgs.push(json!({ "role": "tool", "tool_call_id": call_id, "content": output }));
                }
                if !tool_images.is_empty() {
                    let mut parts = vec![json!({ "type": "text", "text": "Images returned by the tool calls above:" })];
                    parts.extend(tool_images);
                    msgs.push(json!({ "role": "user", "content": parts }));
                }
                // Request preparation only masked what the client sent; these results are new.
                if opts.redact_secrets {
                    guardrails::redact_secrets_in_messages(&mut msgs[results_start..]);
                }
            }
            if round_had_success {
                consecutive_error_rounds = 0;
            } else {
                consecutive_error_rounds += 1;
                if consecutive_error_rounds >= MAX_ERROR_ROUNDS {
                    stop_reason = "consecutive tool errors detected";
                    break;
                }
            }
        }
        Ok(ToolLoopEnd::Paused(stop_reason))
    }

    /// Strips tools and asks the model to write its final answer from what it has gathered.
    pub(super) fn disable_tools_for_wrap_up(body: &mut Value, stop_reason: &str, caller_stream: bool) {
        if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
            msgs.push(json!({
                "role": "user",
                "content": format!("[System: Tool loop paused ({stop_reason}). Tools are now disabled. Do NOT output <tool_call> tags or call any more tools. Using only the information already gathered above, write your complete final answer now.]")
            }));
        }
        if let Some(obj) = body.as_object_mut() {
            obj.remove("tools");
            obj.remove("tool_choice");
            obj.insert("stream".into(), json!(caller_stream));
        }
    }
}

#[cfg(test)]
mod tests;
