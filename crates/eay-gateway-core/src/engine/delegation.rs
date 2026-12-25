//! Subagent delegation: team rosters, run lifecycle, cancellation and the `eay_delegate` runner.

use super::*;

/// How long a `delegate` call waits for its subagent.
pub(super) const DELEGATE_WAIT_SECS: u64 = 600;

/// Roster for one request. `id` is empty until the header or the session has been resolved.
pub(super) struct ResolvedTeam {
    pub(super) id: Option<String>,
    pub(super) members: Vec<String>,
}

/// Text of an OpenAI chat completion. Content may be a string or a list of parts.
pub(super) fn message_text(reply: &Value) -> String {
    let content = &reply["choices"][0]["message"]["content"];
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    content
        .as_array()
        .map(|parts| parts.iter().filter_map(|p| p["text"].as_str().or_else(|| p.as_str())).collect::<Vec<_>>().join(""))
        .unwrap_or_default()
}

/// Saved agents the speaker may hand work to. With a roster, only its other members.
pub(super) fn roster_agents(agents: &[(String, String)], current: &str, members: Option<&[String]>) -> Vec<(String, String)> {
    agents.iter().filter(|(name, _)| name != current && members.is_none_or(|ms| ms.iter().any(|m| m == name))).cloned().collect()
}

pub(super) fn delegate_report(role: &str, agent: Option<&str>, body: &str) -> String {
    match agent.filter(|a| !a.is_empty()) {
        Some(a) => format!("[{role} · {a}]\n{body}"),
        None => format!("[{role}]\n{body}"),
    }
}

/// The client request, once it has delegated, so the run tree has a root to hang the team on.
/// Dropped without `settle` (the client left, or the request failed) cancels the team.
pub(super) struct TeamRoot {
    pub(super) engine: GatewayEngine,
    pub(super) id: String,
    pub(super) active: bool,
    pub(super) settled: bool,
}

impl TeamRoot {
    pub(super) fn settle_json(&mut self, reply: &Value) {
        if !self.active || self.settled {
            return;
        }
        self.settled = true;
        if let Some(r) = self.engine.activity.finish_run(&self.id, Some(message_text(reply)), None) {
            self.engine.store.save_subagent_run(&r);
        }
    }

    pub(super) fn settle_chat(&mut self, reply: &ChatReply) {
        match reply {
            ChatReply::Json(v) => self.settle_json(v),
            ChatReply::Stream(_) if self.active && !self.settled => {
                self.settled = true;
                if let Some(r) = self.engine.activity.finish_run(&self.id, None, None) {
                    self.engine.store.save_subagent_run(&r);
                }
            }
            ChatReply::Stream(_) => {}
        }
    }
}

impl Drop for TeamRoot {
    fn drop(&mut self) {
        if !self.active || self.settled {
            return;
        }
        self.engine.cancel_subagent(&self.id);
    }
}

/// Tells the event stream that a chat run ended early because its client left. Without it a console
/// that reconnects shows the last phase (a tool call, an approval) as still running.
pub(super) struct ClientLeft {
    pub(super) activity: ActivityHub,
    pub(super) id: String,
    pub(super) parent_id: Option<String>,
    pub(super) agent: Option<String>,
    /// The run reached its reply or its error.
    pub(super) ended: bool,
}

impl Drop for ClientLeft {
    fn drop(&mut self) {
        // A run in the tree that is already cancelled has sent this event itself.
        if self.ended || self.activity.get_run(&self.id).is_some_and(|r| r.is_finished()) {
            return;
        }
        self.activity.emit_phase(
            &self.id,
            self.parent_id.as_deref(),
            self.agent.as_deref(),
            "cancelled",
            "Cancelled: the client disconnected",
            None,
            None,
        );
    }
}

/// Cancels the subagent (and everything it started) if this is dropped while the run is still going.
/// That covers a client disconnect and a delegate wait that gives up.
pub(super) struct StopOnDrop {
    pub(super) engine: GatewayEngine,
    pub(super) id: String,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.engine.cancel_subagent(&self.id);
    }
}

impl GatewayEngine {
    /// Members of the roster for this request. `None` means every saved agent may be delegated to.
    /// A header binds the session; later requests on that session reuse it. Two sessions may name
    /// the same roster and still keep separate transcripts.
    pub(super) fn resolve_team(&self, opts: &ChatOptions, session_storage: Option<&str>) -> Result<Option<ResolvedTeam>, ChatError> {
        if let Some(members) = &opts.team_members {
            return Ok(Some(ResolvedTeam { id: opts.team.clone().filter(|id| !id.is_empty()), members: members.clone() }));
        }
        let named = match &opts.team {
            Some(raw) => {
                let name = raw.trim();
                if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                    return Err(ChatError::BadRequest("Team id or name must use only letters, digits, '-' or '_'".into()));
                }
                Some(name.to_string())
            }
            None => session_storage.and_then(|id| self.store.session_team(id)),
        };
        let Some(token) = named else { return Ok(None) };
        let team = self.lookup_team(&token)?;
        // Store the id, even when the request named the team by its label.
        if opts.team.is_some() {
            if let Some(id) = session_storage {
                self.store.set_session_team(id, &team.id).map_err(ChatError::BadRequest)?;
            }
        }
        Ok(Some(ResolvedTeam { id: Some(team.id), members: team.members }))
    }

    /// `token` is a team id, or a name when exactly one team uses it.
    pub(super) fn lookup_team(&self, token: &str) -> Result<crate::store::TeamRecord, ChatError> {
        if let Some(team) = self.store.get_team(token) {
            return Ok(team);
        }
        let same: Vec<_> = self.store.list_teams().into_iter().filter(|t| t.name == token).collect();
        match same.as_slice() {
            [team] => Ok(team.clone()),
            [] => Err(ChatError::NotFound(format!("Team '{token}' not found"))),
            _ => Err(ChatError::BadRequest(format!("More than one team is named '{token}'. Send the team id."))),
        }
    }

    /// Starts a subagent in the background. It runs under `key` (budgets and limits apply), may use the
    /// MCP servers in `opts.mcp_servers`, waits for a free slot (at most `MAX_CONCURRENT_SUBAGENTS` run at
    /// once), and is saved to the store when it finishes so history survives restarts.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_subagent(
        &self,
        key: Option<VirtualKeyRecord>,
        role: String,
        model: String,
        prompt: String,
        system: Option<String>,
        parent_id: Option<String>,
        mut opts: ChatOptions,
    ) -> SubagentRun {
        let id = format!("sub_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let run = self.activity.create_run_with(
            id.clone(),
            opts.session_id.clone(),
            role.clone(),
            model.clone(),
            parent_id,
            key.as_ref().map(|k| k.id.clone()),
        );
        opts.run_id = Some(id.clone());
        opts.agent_label = Some(role);

        let mut msgs = Vec::new();
        if let Some(sys) = system.filter(|s| !s.trim().is_empty()) {
            msgs.push(json!({ "role": "system", "content": sys }));
        }
        msgs.push(json!({ "role": "user", "content": prompt }));
        let body = json!({ "model": model, "messages": msgs, "stream": false });

        let engine = self.clone();
        let task_id = id.clone();
        let handle = tokio::spawn(async move {
            // Closed only if the hub is dropped; then just run unthrottled.
            let _permit = engine.activity.slots.clone().acquire_owned().await.ok();
            let result = engine.chat_completions_with_options(key, body, opts).await;
            let finished = match result {
                Ok(ChatReply::Json(v)) => engine.activity.finish_run(&task_id, Some(message_text(&v)), None),
                Ok(ChatReply::Stream(_)) => engine.activity.finish_run(&task_id, Some(String::new()), None),
                Err(e) => {
                    let msg = e.message().to_string();
                    engine.activity.finish_run(&task_id, None, Some(msg))
                }
            };
            if let Some(r) = finished {
                engine.store.save_subagent_run(&r);
            }
        });
        self.activity.attach_task(&id, handle.abort_handle());
        run
    }

    /// Runs one `delegate` tool call: starts a subagent one level deeper, under the same key, with
    /// at most the parent's permissions, waits for it, and returns its answer as the tool result.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_delegate(
        &self,
        key: Option<VirtualKeyRecord>,
        args: &Value,
        default_model: &str,
        parent_run: &str,
        parent_agent: Option<&str>,
        child_policy: &crate::mcp::ToolPolicy,
        depth: u32,
        mcp_servers: &[String],
        mcp_allowed: bool,
        team_members: Option<&[String]>,
        team_id: Option<&str>,
        project: Option<&str>,
        project_root_override: Option<&str>,
        web_search: bool,
        skills: &[String],
        cortex_off: bool,
        redact_secrets: bool,
        app: Option<&str>,
        usage_run: Option<&str>,
    ) -> String {
        let task = args["task"].as_str().unwrap_or("").trim();
        if task.is_empty() {
            return "delegate needs a non-empty `task`.".into();
        }
        let role = args["role"].as_str().filter(|r| !r.trim().is_empty()).unwrap_or("Subagent").to_string();
        let agent_name = args["agent"].as_str().map(str::trim).filter(|a| !a.is_empty()).map(str::to_string);
        if let Some(agent) = agent_name.as_deref() {
            if let Some(members) = team_members {
                if !members.iter().any(|m| m == agent) {
                    return delegate_report(&role, Some(agent), &format!("Agent '{agent}' is not on this team."));
                }
            }
        }
        // A saved agent brings its own model, skills, personality and tool policy; its policy still
        // applies on top of the parent's, so it can never get more than the parent had.
        let model = match agent_name.as_deref() {
            Some(agent) => match self.store.get_agent(agent).filter(|a| a.enabled) {
                Some(_) => format!("agent/{agent}"),
                None => return delegate_report(&role, agent_name.as_deref(), &format!("No enabled agent named '{agent}'.")),
            },
            None => args["model"].as_str().filter(|m| !m.trim().is_empty()).unwrap_or(default_model).to_string(),
        };
        let opts = ChatOptions {
            mcp_servers: mcp_servers.to_vec(),
            mcp_allowed,
            inherited_policy: Some(child_policy.clone()),
            depth: depth + 1,
            team: team_id.filter(|id| !id.is_empty()).map(str::to_string),
            team_members: team_members.map(|m| m.to_vec()),
            project: project.map(str::to_string),
            project_root_override: project_root_override.map(str::to_string),
            web_search,
            skills: skills.to_vec(),
            cortex_off,
            redact_secrets,
            app: app.map(str::to_string),
            usage_run: usage_run.map(str::to_string),
            ..Default::default()
        };
        let root = self.activity.team_root(parent_run);
        let thread = self.activity.team_post(&root, &role, &format!("started: {}", clip_chars(task, 300)));
        let parent = parent_agent.unwrap_or("the lead");
        let system = Some(format!(
            "You are a subagent started by {parent}. You share a team thread with the lead and the other workers in this run. Nobody outside this run can read it.\n\nTeam thread:\n{thread}\n\nPost a finding with eay_say, then reply with your result."
        ));
        let run = self.spawn_subagent(key, role.clone(), model, task.to_string(), system, Some(parent_run.to_string()), opts);
        // Dropped while still waiting (client disconnect) stops this worker and anyone it started.
        let stop = StopOnDrop { engine: self.clone(), id: run.id.clone() };
        let waited = self.activity.wait_run(&run.id, std::time::Duration::from_secs(DELEGATE_WAIT_SECS)).await;
        let body = match &waited {
            Some(r) if r.phase == "completed" => r.output.clone().unwrap_or_default(),
            Some(r) if r.is_finished() => format!("Subagent '{role}' {}: {}", r.phase, r.error.clone().unwrap_or_default()),
            _ => format!("Subagent '{role}' did not finish within {DELEGATE_WAIT_SECS}s and was stopped."),
        };
        drop(stop);
        let _ = self.activity.team_post(&root, &role, &format!("finished: {}", clip_chars(&body, 400)));
        delegate_report(&role, agent_name.as_deref(), &body)
    }

    /// Stops a run and every run under it, and saves the ones that were still going.
    pub fn cancel_subagent(&self, id: &str) -> bool {
        let stopped = self.activity.cancel_tree(id);
        let mut any = !stopped.is_empty();
        for id in &stopped {
            if let Some(r) = self.activity.get_run(id) {
                self.store.save_subagent_run(&r);
            }
        }
        // A client request that delegated has a tree root but no task. Mark that root too.
        if let Some(r) = self.activity.mark_cancelled(id) {
            self.store.save_subagent_run(&r);
            any = true;
        }
        any
    }

    /// Loads saved subagent history into the live hub; call once at startup.
    pub fn restore_subagent_history(&self) {
        self.activity.restore_runs(self.store.list_subagent_runs(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agents(names: &[&str]) -> Vec<(String, String)> {
        names.iter().map(|n| (n.to_string(), format!("{n} agent"))).collect()
    }

    fn names(list: Vec<(String, String)>) -> Vec<String> {
        list.into_iter().map(|(n, _)| n).collect()
    }

    #[test]
    fn roster_agents_excludes_the_current_speaker() {
        assert_eq!(names(roster_agents(&agents(&["lead", "coder"]), "lead", None)), vec!["coder"]);
    }

    #[test]
    fn roster_agents_without_a_roster_offers_every_other_agent() {
        assert_eq!(names(roster_agents(&agents(&["a", "b", "c"]), "a", None)), vec!["b", "c"]);
    }

    #[test]
    fn roster_agents_with_a_roster_offers_only_its_members() {
        let members = vec!["c".to_string()];
        assert_eq!(names(roster_agents(&agents(&["a", "b", "c"]), "a", Some(&members))), vec!["c"]);
    }

    #[test]
    fn delegate_report_labels_the_role_and_the_agent() {
        assert_eq!(delegate_report("report", Some("coder"), "done"), "[report · coder]\ndone");
    }

    #[test]
    fn delegate_report_omits_a_blank_agent_name() {
        assert_eq!(delegate_report("report", Some(""), "done"), "[report]\ndone");
    }
}
