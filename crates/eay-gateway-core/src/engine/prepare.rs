//! Request preparation: resolves the agent/project/team/session a chat request runs as and
//! builds the system prompt (project rules, persona, skills, web-search notice, guardrails).

use super::*;

/// Everything later phases need to know about a chat request once its prompt is built.
pub(super) struct PreparedChat {
    pub(super) raw_model: String,
    pub(super) req_model: String,
    pub(super) media_req: crate::translate::MediaRequirements,
    pub(super) running_agent: Option<String>,
    pub(super) agent_label: Option<String>,
    pub(super) agent_tool_policy: crate::mcp::ToolPolicy,
    pub(super) agent_mcp: Vec<String>,
    pub(super) incoming_turns: Vec<Value>,
    pub(super) session_key: Option<String>,
    pub(super) project_root: Option<String>,
    pub(super) project_mcp: Vec<String>,
    pub(super) effective_web_search: bool,
    pub(super) deep_research: bool,
    pub(super) has_skill_catalog: bool,
    pub(super) team_id: Option<String>,
    pub(super) team_members: Option<Vec<String>>,
    pub(super) usage_tags: UsageTags,
    /// Cortex is active for this run: the Core was injected and `cortex_*` tools are offered.
    pub(super) cortex_active: bool,
    /// Size of the injected Core.
    pub(super) cortex_core_tokens: usize,
    /// Knowledge that changed since the session's Core was rendered, for the newest message.
    pub(super) cortex_note: Option<String>,
}

/// A Core unused for this long is rendered again: no provider keeps a prompt cache longer.
const SESSION_CORE_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// The Core a session started with. It sits in the first system message, so replacing it in the middle
/// of a session loses the provider's prompt cache for the whole history.
/// shortcut: kept in memory, so a gateway restart renders it again; store it with the session if that gets common.
pub(super) struct SessionCore {
    settings: crate::cortex::CortexSettings,
    core: String,
    knowledge: Vec<crate::cortex::KnowledgeEntry>,
    used: std::time::Instant,
}

impl GatewayEngine {
    /// Resolves who/what this request runs as and rewrites `body` into the final prompt.
    pub(super) fn prepare_chat(
        &self,
        key: Option<&VirtualKeyRecord>,
        body: &mut Value,
        opts: &ChatOptions,
    ) -> Result<PreparedChat, ChatError> {
        normalize_text_documents(body);
        let media_req = detect_media_requirements(body);
        let raw_model = body.get("model").and_then(|m| m.as_str()).unwrap_or("auto").to_string();
        let (parsed_model, model_skills) = split_model_and_skills(&raw_model);

        let mut base_model = parsed_model.to_string();
        let mut combined_skills: Vec<String> = Vec::new();
        let mut agent_personality: Option<(String, String)> = None;
        // The agent profile this request runs as, with or without a personality.
        let mut running_agent: Option<String> = None;
        let mut agent_tool_policy = crate::mcp::ToolPolicy::default();
        let mut agent_mcp: Vec<String> = Vec::new();

        if let Some(agent_name) = base_model.strip_prefix("agent/") {
            let agent = self
                .store
                .get_agent(agent_name)
                .filter(|a| a.enabled)
                .ok_or_else(|| ChatError::NotFound(format!("Agent profile '{agent_name}' not found or disabled")))?;
            // It reads and changes the whole gateway, like the admin API.
            if agent.name == crate::control::ASSISTANT_AGENT && !opts.mcp_allowed {
                return Err(ChatError::Forbidden(format!(
                    "Agent '{agent_name}' needs admin access (`x-admin-token`, or a local request when no admin token is set)"
                )));
            }
            base_model = agent.model.clone();
            running_agent = Some(agent.name.clone());
            combined_skills.extend(agent.skills);
            agent_mcp = agent.mcp;
            agent_tool_policy = if agent.name == crate::control::ASSISTANT_AGENT {
                crate::control::assistant_policy(&self.store)
            } else {
                agent.tool_policy.clone()
            };
            let personality =
                if agent.name == crate::control::ASSISTANT_AGENT { crate::control::KNOWLEDGE.to_string() } else { agent.personality };
            if !personality.is_empty() {
                agent_personality = Some((agent.name, personality));
            }
            if body.get("temperature").is_none() {
                if let Some(t) = agent.temperature {
                    body["temperature"] = json!(t);
                }
            }
            if body.get("max_tokens").is_none() && body.get("max_completion_tokens").is_none() {
                if let Some(mt) = agent.max_tokens {
                    body["max_tokens"] = json!(mt);
                }
            }
        }
        body["model"] = json!(base_model);

        if let Some(ks) = key.and_then(|k| k.default_skills.as_ref()) {
            combined_skills.extend(ks.iter().cloned());
        }
        combined_skills.extend(opts.skills.iter().cloned());
        combined_skills.extend(model_skills);

        let incoming_turns: Vec<Value> = body
            .get("messages")
            .and_then(|m| m.as_array())
            .map(|arr| arr.iter().filter(|m| !matches!(m["role"].as_str(), Some("system" | "developer"))).cloned().collect())
            .unwrap_or_default();

        // Sessions are namespaced by caller so one key cannot read or extend another key's memory.
        let session_key = opts.session_id.as_deref().map(|sid| session_storage_id(key, sid));
        let project = self.resolve_project(key, opts, session_key.as_deref())?;

        // Cascade per-project defaults stored in `project.metadata.defaults` (Project → Agent → Session).
        let mut project_mcp: Vec<String> = Vec::new();
        let mut effective_web_search = opts.web_search || opts.deep_research;
        // Only the top-level run follows the research protocol; its subagents just get web tools.
        let deep_research = opts.deep_research && opts.depth == 0;
        if let Some(defaults) = project.as_ref().and_then(|p| p.metadata.get("defaults")).and_then(|v| v.as_object()) {
            let skills_disabled = combined_skills.iter().any(|s| matches!(s.trim(), "none" | "-"));
            if !skills_disabled {
                let mode = defaults.get("skillsMode").and_then(|v| v.as_str()).unwrap_or("inherit");
                match mode {
                    "auto" => {
                        if !combined_skills.iter().any(|s| s.trim() == "*") {
                            combined_skills.push("*".to_string());
                        }
                    }
                    "custom" => {
                        if let Some(arr) = defaults.get("skills").and_then(|v| v.as_array()) {
                            for item in arr.iter().filter_map(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                                if !combined_skills.iter().any(|s| s == item) {
                                    combined_skills.push(item.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(arr) = defaults.get("mcpServers").and_then(|v| v.as_array()) {
                for srv in arr.iter().filter_map(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    if !project_mcp.iter().any(|m| m == srv) {
                        project_mcp.push(srv.to_string());
                    }
                }
            }
            if !effective_web_search && defaults.get("webSearch").and_then(|v| v.as_bool()) == Some(true) {
                effective_web_search = true;
            }
        }
        let roster = self.resolve_team(opts, session_key.as_deref())?;
        let team_id = roster.as_ref().and_then(|t| t.id.clone());
        let team_members = roster.map(|t| t.members);
        if let (Some(name), Some(members)) = (running_agent.as_deref(), team_members.as_ref()) {
            if !members.iter().any(|m| m == name) {
                return Err(ChatError::BadRequest(format!("Agent '{name}' is not on this team")));
            }
        }
        if let Some(sid) = &session_key {
            let mut history = self.store.get_session_messages(sid);
            history.truncate(history::stored_before(&history, &incoming_turns));
            let history = history::prompt_window(history);
            if !history.is_empty() {
                if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
                    let sys: Vec<Value> =
                        msgs.iter().filter(|m| matches!(m["role"].as_str(), Some("system" | "developer"))).cloned().collect();
                    let non_sys: Vec<Value> =
                        msgs.iter().filter(|m| !matches!(m["role"].as_str(), Some("system" | "developer"))).cloned().collect();
                    msgs.clear();
                    msgs.extend(sys);
                    msgs.extend(history);
                    msgs.extend(non_sys);
                }
            }
        }

        let agent_label = opts.agent_label.clone().or_else(|| agent_personality.as_ref().map(|(n, _)| n.clone()));
        // Usage names the saved agent. A worker with no profile keeps its role. A raw model stays blank.
        let usage_agent = running_agent.clone().or(agent_label.clone()).filter(|name| !name.is_empty());
        let mut usage_tags = UsageTags {
            agent: usage_agent,
            team: team_id.clone(),
            project: project.as_ref().map(|p| p.id.clone()),
            source: opts.source.clone(),
            app: opts.app.clone(),
            cortex: None,
            run: None,
            saved_chars: opts.saved_chars.unwrap_or(0),
        };
        // The project's instructions come first, so an agent's personality and skills refine them.
        let base_project_root = project.as_ref().and_then(|p| p.root.clone());
        let project_root = opts.project_root_override.clone().or_else(|| base_project_root.clone());
        // Cortex: refresh the Map (cheap, hash-based) and render the Core for the prompt.
        let cortex_core = match (&project_root, opts.cortex_off) {
            (Some(root), false) => self.cortex_core_for(session_key.as_deref(), root),
            _ => None,
        };
        let (cortex_core, cortex_note) = cortex_core.unzip();
        let cortex_note = cortex_note.flatten();
        let cortex_active = cortex_core.is_some();
        usage_tags.cortex = project_root.as_ref().map(|_| cortex_active);
        let project_text = project.as_ref().map(|p| {
            let mut text = p.instructions.trim().to_string();
            if let Some(root) = &project_root {
                let cortex_hint = if cortex_active {
                    " Project Cortex (below) is a partial overview: look up what it does not name with the cortex tool, before list_dir, find_files, read_file or grep."
                } else {
                    ""
                };
                let note = format!(
                    "You work in the project folder {root}.{cortex_hint} Use the {} tools (paths relative to that folder) to inspect files, edit code, check git status, save durable facts via save_memory, and run terminal commands (run_command) to verify builds and tests. For multi-step tasks (3+ steps), call update_steps to show and update your live progress checklist. When asked for charts, diagrams, or interactive visual widgets, emit a self-contained ```widget (HTML/CSS/JS/SVG) or ```svg fenced block so it renders inline. When asked to create tickets, tasks, or break a plan/spec into issues (e.g. with @to-tickets), ALWAYS create real project tasks using the eay_tasks tools (create_task, link_blocker, list_tasks, update_task, add_comment) so they appear on the project's Kanban board and Dependency Graph instead of writing scratch Markdown issue files.",
                    crate::workspace::SERVER
                );
                let local_rules = crate::workspace::load_project_rules(std::path::Path::new(root))
                    .or_else(|| base_project_root.as_deref().and_then(|br| crate::workspace::load_project_rules(std::path::Path::new(br))));
                let local_memory = crate::workspace::load_project_memory(std::path::Path::new(root))
                    .or_else(|| base_project_root.as_deref().and_then(|br| crate::workspace::load_project_memory(std::path::Path::new(br))));
                let mut combined_note = match local_rules {
                    Some(rules) => format!("{note}\n\n[Project Rules (.eay/rules.md)]\n{rules}"),
                    None => note,
                };
                // With Cortex on, memory.md lives in Knowledge (migrated once), so it is not repeated here.
                if let Some(mem) = local_memory.filter(|_| !cortex_active) {
                    combined_note.push_str(&format!("\n\n[Project Memory (.eay/memory.md)]\n{mem}"));
                }
                if let Some(core) = &cortex_core {
                    combined_note.push_str(&format!("\n\n[Project Cortex]\n{core}"));
                }
                text = if text.is_empty() { combined_note } else { format!("{combined_note}\n\n{text}") };
            }
            text
        });
        if let Some(text) = project_text.filter(|t| !t.is_empty()) {
            if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
                let name = project.as_ref().map(|p| p.name.as_str()).unwrap_or("");
                msgs.insert(0, json!({ "role": "system", "content": format!("[Project: {name}]\n{text}") }));
            }
        }
        if let Some((name, persona)) = agent_personality {
            if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
                let at = usize::from(msgs.first().and_then(|m| m["content"].as_str()).is_some_and(|c| c.starts_with("[Project: ")));
                msgs.insert(at, json!({ "role": "system", "content": format!("[Agent Personality: {name}]\n{persona}") }));
            }
        }
        let has_skill_catalog = self.inject_skills(body, &combined_skills);
        if effective_web_search {
            if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
                let today = chrono::Local::now().format("%Y-%m-%d");
                let content = if deep_research {
                    crate::search::deep_research_prompt(&today.to_string())
                } else {
                    format!("[Web Search Enabled · Today is {today}]\nYou have live internet access via web_search and web_fetch tools. Always trust fresh search results over your training cutoff for current events, news, market data, and recent releases. Fetch promising URLs to verify details and cite sources with clickable Markdown links.")
                };
                msgs.insert(0, json!({ "role": "system", "content": content }));
            }
        }
        // After the session's history is in place, so a result is the same in every turn.
        if opts.saved_chars.is_none() && self.token_saver_on(opts) {
            usage_tags.saved_chars = crate::token_saver::apply(body);
        }
        if opts.redact_secrets {
            guardrails::redact_secrets_in_body(body);
        }
        // Compact oversized outputs from older turns once before the tool loop (keeps mid-turn prompt cache intact).
        guardrails::compact_old_tool_outputs(body);
        if opts.max_context_chars > 0 {
            guardrails::trim_context_messages(body, opts.max_context_chars);
        }

        Ok(PreparedChat {
            raw_model,
            req_model: base_model,
            media_req,
            running_agent,
            agent_label,
            agent_tool_policy,
            agent_mcp,
            incoming_turns,
            session_key,
            project_root,
            project_mcp,
            effective_web_search,
            deep_research,
            has_skill_catalog,
            team_id,
            team_members,
            usage_tags,
            cortex_active,
            cortex_core_tokens: cortex_core.as_deref().map_or(0, crate::cortex::estimate_tokens),
            cortex_note,
        })
    }

    /// Refreshes the Map and returns the Core with the Knowledge that changed since it was rendered, or
    /// `None` when Cortex is disabled, the project is below `min_files`, or the folder cannot be indexed
    /// (the run then behaves exactly as without Cortex). A session keeps its first Core until the
    /// Cortex settings change.
    fn cortex_core_for(&self, session: Option<&str>, folder: &str) -> Option<(String, Option<String>)> {
        let root = std::path::Path::new(folder);
        let settings = crate::cortex::load_settings(root);
        if !settings.enabled {
            return None;
        }
        // The Map stays fresh for the Cortex tab even when the project is too small to inject it.
        let files = match crate::cortex::refresh_map(root) {
            Ok((map, _)) => map.files.len(),
            Err(e) => {
                tracing::warn!("cortex map refresh failed for {}: {e}", root.display());
                return None;
            }
        };
        let slot = session.map(|s| (s.to_string(), folder.to_string()));
        if let Some(slot) = &slot {
            let mut cores = self.cortex_cores.lock();
            cores.retain(|_, c| c.used.elapsed() < SESSION_CORE_TTL);
            if let Some(first) = cores.get_mut(slot).filter(|c| c.settings == settings) {
                first.used = std::time::Instant::now();
                let (core, before) = (first.core.clone(), first.knowledge.clone());
                drop(cores);
                let note = crate::cortex::knowledge_changes(&before, &crate::cortex::list_knowledge(root));
                return Some((core, note));
            }
        }
        if files < settings.min_files {
            return None;
        }
        let core = crate::cortex::render_core(root, settings.core_budget_tokens);
        if let Some(slot) = slot {
            let knowledge = crate::cortex::list_knowledge(root);
            let first = SessionCore { settings, core: core.clone(), knowledge, used: std::time::Instant::now() };
            self.cortex_cores.lock().insert(slot, first);
        }
        Some((core, None))
    }
}

/// Adds `note` to the newest user message, the only place where new text leaves the cached prompt alone.
pub(super) fn add_to_newest_user_message(body: &mut Value, note: &str) {
    let newest = body["messages"].as_array_mut().and_then(|msgs| msgs.iter_mut().rfind(|m| m["role"] == "user"));
    match newest.map(|m| &mut m["content"]) {
        Some(Value::String(text)) => text.push_str(&format!("\n\n{note}")),
        Some(Value::Array(parts)) => parts.push(json!({ "type": "text", "text": note })),
        _ => {}
    }
}
