//! HTTP routes for project-scoped Tasks & Tickets (`/gateway/projects/:id/tasks*`).

use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::{
    engine::{ChatOptions, ChatReply, GatewayEngine},
    store::{CreateTaskInput, ProjectTaskRecord, UpdateTaskPatch},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
pub struct ListTasksQuery {
    #[serde(default)]
    frontier: bool,
    status: Option<String>,
}

#[derive(Deserialize)]
pub struct BatchCreateTasksPayload {
    tasks: Vec<CreateTaskInput>,
}

#[derive(Deserialize)]
pub struct AddDependencyPayload {
    blocker_id: String,
}

#[derive(Deserialize)]
pub struct AddCommentPayload {
    body: String,
    #[serde(default)]
    author_kind: Option<String>,
    #[serde(default)]
    author_name: Option<String>,
}

fn map_store_err(err: String) -> GatewayError {
    if err.contains("not found") {
        GatewayError::NotFound(err)
    } else {
        GatewayError::BadRequest(err)
    }
}

fn emit_task_event(engine: &GatewayEngine, project_id: &str, phase: &str, message: String, detail: Value) {
    let task_id = detail.get("id").and_then(Value::as_str);
    engine.activity.emit_phase(project_id, None, Some("tasks"), phase, message, task_id, None);
}

/// `GET /gateway/projects/:id/tasks?frontier=true&status=`
pub async fn handle_list_tasks(
    State(engine): State<GatewayEngine>,
    Path(project_id): Path<String>,
    Query(q): Query<ListTasksQuery>,
) -> Result<Json<Value>, GatewayError> {
    let mut tasks = if q.frontier {
        engine.store.list_frontier_tasks(&project_id).map_err(map_store_err)?
    } else {
        engine.store.list_tasks(&project_id).map_err(map_store_err)?
    };
    if let Some(status) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let wanted = status.to_ascii_lowercase();
        tasks.retain(|t| t.status == wanted);
    }
    Ok(Json(json!({ "tasks": tasks })))
}

/// `POST /gateway/projects/:id/tasks`
pub async fn handle_create_task(
    State(engine): State<GatewayEngine>,
    Path(project_id): Path<String>,
    Json(input): Json<CreateTaskInput>,
) -> Result<Json<Value>, GatewayError> {
    let task = engine.store.create_task(&project_id, &input).map_err(map_store_err)?;
    emit_task_event(
        &engine,
        &project_id,
        "task_created",
        format!("Created {} — {}", task.key, task.title),
        serde_json::to_value(&task).unwrap_or_default(),
    );
    Ok(Json(json!({ "task": task })))
}

/// `POST /gateway/projects/:id/tasks/batch`
pub async fn handle_create_tasks_batch(
    State(engine): State<GatewayEngine>,
    Path(project_id): Path<String>,
    Json(payload): Json<BatchCreateTasksPayload>,
) -> Result<Json<Value>, GatewayError> {
    let tasks = engine.store.create_tasks_batch(&project_id, &payload.tasks).map_err(map_store_err)?;
    for task in &tasks {
        emit_task_event(
            &engine,
            &project_id,
            "task_created",
            format!("Created {} — {}", task.key, task.title),
            serde_json::to_value(task).unwrap_or_default(),
        );
    }
    Ok(Json(json!({ "tasks": tasks, "count": tasks.len() })))
}

/// `GET /gateway/projects/:id/tasks/:task_id`
pub async fn handle_get_task(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;
    Ok(Json(json!({ "task": detail })))
}

/// `PATCH /gateway/projects/:id/tasks/:task_id`
pub async fn handle_update_task(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(patch): Json<UpdateTaskPatch>,
) -> Result<Json<Value>, GatewayError> {
    let task = engine
        .store
        .update_task(&project_id, &task_id, &patch)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;
    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("Updated {} ({})", task.key, task.status),
        serde_json::to_value(&task).unwrap_or_default(),
    );
    Ok(Json(json!({ "task": task })))
}

/// `DELETE /gateway/projects/:id/tasks/:task_id`
pub async fn handle_delete_task(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let deleted = engine.store.delete_task(&project_id, &task_id).map_err(map_store_err)?;
    if deleted {
        emit_task_event(
            &engine,
            &project_id,
            "task_deleted",
            format!("Deleted task {task_id}"),
            json!({ "id": task_id, "project_id": project_id }),
        );
    }
    Ok(Json(json!({ "status": if deleted { "deleted" } else { "not_found" } })))
}

/// `POST /gateway/projects/:id/tasks/:task_id/dependencies`
pub async fn handle_add_task_dependency(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(payload): Json<AddDependencyPayload>,
) -> Result<Json<Value>, GatewayError> {
    let task = engine.store.add_task_dependency(&project_id, &task_id, &payload.blocker_id).map_err(map_store_err)?;
    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("Updated blockers on {}", task.key),
        serde_json::to_value(&task).unwrap_or_default(),
    );
    Ok(Json(json!({ "task": task })))
}

/// `DELETE /gateway/projects/:id/tasks/:task_id/dependencies/:blocker_id`
pub async fn handle_remove_task_dependency(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id, blocker_id)): Path<(String, String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let task = engine.store.remove_task_dependency(&project_id, &task_id, &blocker_id).map_err(map_store_err)?;
    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("Updated blockers on {}", task.key),
        serde_json::to_value(&task).unwrap_or_default(),
    );
    Ok(Json(json!({ "task": task })))
}

/// `POST /gateway/projects/:id/tasks/:task_id/comments`
pub async fn handle_add_task_comment(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(payload): Json<AddCommentPayload>,
) -> Result<Json<Value>, GatewayError> {
    let author_kind = payload.author_kind.as_deref().unwrap_or("user");
    let author_name = payload.author_name.as_deref().unwrap_or("");
    let comment = engine.store.add_task_comment(&project_id, &task_id, author_kind, author_name, &payload.body).map_err(map_store_err)?;
    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("Comment added on {task_id}"),
        json!({ "id": task_id, "project_id": project_id, "comment": comment }),
    );
    Ok(Json(json!({ "comment": comment })))
}

// ---- #37: Dedicated Ticket Run, Review Gate & Auto-run Frontier ------------

#[derive(Deserialize, Default)]
pub struct RunTaskPayload {
    #[serde(default)]
    prompt_override: Option<String>,
    #[serde(default)]
    model_override: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct ApproveTaskPayload {
    #[serde(default)]
    commit_message: Option<String>,
    #[serde(default)]
    comment: Option<String>,
}

#[derive(Deserialize)]
pub struct RequestChangesPayload {
    feedback: String,
}

fn resolve_task_model(task: &ProjectTaskRecord, model_override: Option<&str>) -> (String, Option<String>) {
    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        return (m.to_string(), None);
    }
    match (task.assignee_kind.as_str(), task.assignee_id.as_deref().map(str::trim).filter(|s| !s.is_empty())) {
        ("agent", Some(name)) => (format!("agent/{name}"), None),
        ("team", Some(team_id)) => ("auto".to_string(), Some(team_id.to_string())),
        ("model", Some(model)) => (model.to_string(), None),
        _ => ("auto".to_string(), None),
    }
}

fn build_task_prompt(task: &ProjectTaskRecord, extra: Option<&str>) -> String {
    let mut prompt = format!("Execute project task **{} — {}**.\n\n", task.key, task.title);
    if !task.description.is_empty() {
        prompt.push_str(&format!("## Description\n{}\n\n", task.description));
    }
    if !task.acceptance_criteria.is_empty() {
        prompt.push_str("## Acceptance Criteria\n");
        for ac in &task.acceptance_criteria {
            prompt.push_str(&format!("- [{}] ({}) {}\n", if ac.done { "x" } else { " " }, ac.id, ac.text));
        }
        prompt.push('\n');
    }
    if let Some(repo) = task.target_repo.as_deref().filter(|s| !s.is_empty()) {
        prompt.push_str(&format!("Target repository folder: `{repo}`.\n"));
    }
    if let Some(extra_text) = extra.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str(&format!("\n## Additional Instructions / Review Feedback\n{extra_text}\n"));
    }
    prompt.push_str("\nWhen finished, summarize what you changed and which acceptance criteria are satisfied.");
    prompt
}

fn dispatch_task_run(
    engine: GatewayEngine,
    project_id: String,
    task: ProjectTaskRecord,
    extra_prompt: Option<String>,
    model_override: Option<String>,
) -> Result<(ProjectTaskRecord, String, String), GatewayError> {
    if task.active_run_id.as_deref().is_some_and(|r| !r.is_empty()) {
        return Err(GatewayError::BadRequest(format!("Task {} already has an active run", task.key)));
    }

    // Optional per-ticket Git branch preparation if branch_name + project root are set
    if let (Some(branch), Some(root)) =
        (task.branch_name.as_deref().filter(|s| !s.is_empty()), engine.store.get_project(&project_id).and_then(|p| p.root))
    {
        let target_repo = task.target_repo.as_deref();
        if eay_gateway_core::workspace::git_action(&root, "checkout", &[], None, false, Some(branch), None, None, target_repo).is_err() {
            let _ =
                eay_gateway_core::workspace::git_action(&root, "create_branch", &[], None, false, Some(branch), None, None, target_repo);
        }
    }

    static RUN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let seq = RUN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let run_id = format!("run_{:x}_{:x}", nanos, seq);
    let session_id = task.session_id.clone().unwrap_or_else(|| format!("sess_{}", task.id));
    let (updated_task, task_run_id) = engine.store.start_task_run(&project_id, &task.id, &run_id, &session_id).map_err(map_store_err)?;

    emit_task_event(
        &engine,
        &project_id,
        "task_run_started",
        format!("Started run for {} ({})", updated_task.key, updated_task.title),
        json!({ "id": updated_task.id, "key": updated_task.key, "run_id": run_id, "session_id": session_id }),
    );
    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("{} moved to in_progress", updated_task.key),
        serde_json::to_value(&updated_task).unwrap_or_default(),
    );

    let (model, team) = resolve_task_model(&updated_task, model_override.as_deref());
    let prompt = build_task_prompt(&updated_task, extra_prompt.as_deref());
    let task_id = updated_task.id.clone();
    let task_key = updated_task.key.clone();
    let skills = updated_task.skills.clone();
    let run_id_bg = run_id.clone();
    let session_id_bg = session_id.clone();

    tokio::spawn(async move {
        let body = json!({
            "model": model,
            "stream": false,
            "messages": [{ "role": "user", "content": prompt }],
        });
        let opts = ChatOptions {
            skills,
            session_id: Some(session_id_bg),
            mcp_allowed: true,
            run_id: Some(run_id_bg.clone()),
            agent_label: Some(format!("task:{task_key}")),
            team,
            project: Some(project_id.clone()),
            source: Some("task-runner".into()),
            ..Default::default()
        };

        match engine.chat_completions_with_options(None, body, opts).await {
            Ok(ChatReply::Json(val)) => {
                let summary = val["choices"][0]["message"]["content"].as_str().unwrap_or("Completed task run.").trim().to_string();
                let tokens = val["usage"]["total_tokens"].as_i64().unwrap_or(0);
                let _ = engine.store.add_task_comment(&project_id, &task_id, "agent", &model, &summary);
                if let Ok(finished) =
                    engine.store.finish_task_run(&project_id, &task_id, &task_run_id, "succeeded", &summary, tokens, 0.0, "in_review")
                {
                    emit_task_event(
                        &engine,
                        &project_id,
                        "task_run_finished",
                        format!("{} ready for review", finished.key),
                        json!({ "id": finished.id, "key": finished.key, "outcome": "succeeded", "status": finished.status }),
                    );
                    emit_task_event(
                        &engine,
                        &project_id,
                        "task_updated",
                        format!("{} moved to in_review", finished.key),
                        serde_json::to_value(&finished).unwrap_or_default(),
                    );
                }
            }
            Ok(ChatReply::Stream(_)) => {
                if let Ok(finished) = engine.store.finish_task_run(
                    &project_id,
                    &task_id,
                    &task_run_id,
                    "succeeded",
                    "Completed streamed run.",
                    0,
                    0.0,
                    "in_review",
                ) {
                    emit_task_event(
                        &engine,
                        &project_id,
                        "task_updated",
                        format!("{} moved to in_review", finished.key),
                        serde_json::to_value(&finished).unwrap_or_default(),
                    );
                }
            }
            Err(err) => {
                let msg = format!("Agent run failed: {err}");
                let _ = engine.store.add_task_comment(&project_id, &task_id, "system", "gateway", &msg);
                if let Ok(finished) =
                    engine.store.finish_task_run(&project_id, &task_id, &task_run_id, "failed", &msg, 0, 0.0, "in_progress")
                {
                    emit_task_event(
                        &engine,
                        &project_id,
                        "task_run_finished",
                        format!("{} run failed", finished.key),
                        json!({ "id": finished.id, "key": finished.key, "outcome": "failed", "error": msg }),
                    );
                    emit_task_event(
                        &engine,
                        &project_id,
                        "task_updated",
                        format!("{} run failed", finished.key),
                        serde_json::to_value(&finished).unwrap_or_default(),
                    );
                }
            }
        }
    });

    Ok((updated_task, run_id, session_id))
}

/// `POST /gateway/projects/:id/tasks/:task_id/run`
pub async fn handle_run_task(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
    payload: Option<Json<RunTaskPayload>>,
) -> Result<Json<Value>, GatewayError> {
    let p = payload.map(|Json(v)| v).unwrap_or_default();
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;
    let (task, run_id, session_id) = dispatch_task_run(engine, project_id, detail.task, p.prompt_override, p.model_override)?;
    Ok(Json(json!({ "task": task, "run_id": run_id, "session_id": session_id })))
}

/// `POST /gateway/projects/:id/tasks/:task_id/approve`
pub async fn handle_approve_task(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
    payload: Option<Json<ApproveTaskPayload>>,
) -> Result<Json<Value>, GatewayError> {
    let p = payload.map(|Json(v)| v).unwrap_or_default();
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;

    if let Some(msg) = p.commit_message.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(root) = engine.store.get_project(&project_id).and_then(|pr| pr.root) {
            let repo = detail.task.target_repo.clone();
            let msg_owned = msg.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                eay_gateway_core::workspace::git_action(&root, "commit", &[], Some(&msg_owned), true, None, None, None, repo.as_deref())
            })
            .await;
        }
    }

    if let Some(note) = p.comment.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = engine.store.add_task_comment(&project_id, &task_id, "user", "reviewer", note);
    }

    let approved = engine
        .store
        .update_task(&project_id, &task_id, &UpdateTaskPatch { status: Some("done".into()), ..Default::default() })
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;

    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("Approved {} → done", approved.key),
        serde_json::to_value(&approved).unwrap_or_default(),
    );

    // Optional Auto-run Frontier dispatch if enabled on project metadata
    let mut auto_dispatched: Vec<String> = Vec::new();
    if let Some(proj) = engine.store.get_project(&project_id) {
        if proj.metadata["auto_run_frontier"].as_bool().unwrap_or(false) {
            let cap = proj.metadata["max_concurrent_task_runs"].as_u64().unwrap_or(2).clamp(1, 5) as usize;
            let active = engine.store.count_active_task_runs(&project_id);
            let slots = cap.saturating_sub(active);
            if slots > 0 {
                if let Ok(frontier) = engine.store.list_frontier_tasks(&project_id) {
                    for candidate in frontier.into_iter().filter(|t| t.assignee_kind != "none").take(slots) {
                        let key = candidate.key.clone();
                        if dispatch_task_run(engine.clone(), project_id.clone(), candidate, None, None).is_ok() {
                            auto_dispatched.push(key);
                        }
                    }
                }
            }
        }
    }

    Ok(Json(json!({ "task": approved, "auto_dispatched": auto_dispatched })))
}

/// `POST /gateway/projects/:id/tasks/:task_id/request-changes`
pub async fn handle_request_task_changes(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(p): Json<RequestChangesPayload>,
) -> Result<Json<Value>, GatewayError> {
    let feedback = p.feedback.trim();
    if feedback.is_empty() {
        return Err(GatewayError::BadRequest("Review feedback is required".into()));
    }
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;
    let _ = engine.store.add_task_comment(&project_id, &task_id, "user", "reviewer", feedback);
    let (task, run_id, session_id) = dispatch_task_run(engine, project_id, detail.task, Some(feedback.to_string()), None)?;
    Ok(Json(json!({ "task": task, "run_id": run_id, "session_id": session_id })))
}

// ---- #38: Skill-Driven AI Ticket Draft Generation --------------------------

#[derive(Deserialize)]
pub struct GenerateTasksPayload {
    prompt: String,
    #[serde(default)]
    skill: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    target_repo: Option<String>,
    #[serde(default)]
    default_assignee_kind: Option<String>,
    #[serde(default)]
    default_assignee_id: Option<String>,
}

fn parse_generated_task_drafts(raw_text: &str) -> Result<Vec<CreateTaskInput>, String> {
    let trimmed = raw_text.trim();
    let stripped = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|i| &rest[i + 1..]).unwrap_or(rest);
        after_lang.trim_end().strip_suffix("```").unwrap_or(after_lang).trim()
    } else {
        trimmed
    };

    let json_slice = if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}')) {
        &stripped[start..=end]
    } else if let (Some(start), Some(end)) = (stripped.find('['), stripped.rfind(']')) {
        &stripped[start..=end]
    } else {
        stripped
    };

    let val: Value = serde_json::from_str(json_slice).map_err(|e| format!("Model output was not valid JSON: {e}"))?;
    let arr = val
        .get("tasks")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
        .ok_or_else(|| "Expected JSON object with `tasks` array".to_string())?;

    let mut drafts: Vec<CreateTaskInput> = Vec::new();
    let mut known_temp_ids: HashSet<String> = HashSet::new();

    for (idx, item) in arr.iter().enumerate() {
        let mut input: CreateTaskInput =
            serde_json::from_value(item.clone()).map_err(|e| format!("Invalid draft task at index {idx}: {e}"))?;
        if input.title.trim().is_empty() {
            continue;
        }
        let tid = input.temp_id.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("draft-{}", idx + 1));
        known_temp_ids.insert(tid.clone());
        input.temp_id = Some(tid);
        if input.status.is_none() {
            input.status = Some("ready".into());
        }
        input.created_by = Some("agent".into());
        drafts.push(input);
    }

    // Strip any unknown temp_id or self-references so batch commit is always clean
    for d in &mut drafts {
        let self_id = d.temp_id.clone().unwrap_or_default();
        d.blocked_by_temp_ids.retain(|b| b != &self_id && known_temp_ids.contains(b));
    }

    Ok(drafts)
}

/// `POST /gateway/projects/:id/tasks/generate`
pub async fn handle_generate_tasks(
    State(engine): State<GatewayEngine>,
    Path(project_id): Path<String>,
    Json(p): Json<GenerateTasksPayload>,
) -> Result<Json<Value>, GatewayError> {
    if p.prompt.trim().is_empty() {
        return Err(GatewayError::BadRequest("prompt is required".into()));
    }
    let project =
        engine.store.get_project(&project_id).ok_or_else(|| GatewayError::NotFound(format!("Project '{project_id}' not found")))?;

    let skill_name = p
        .skill
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| engine.store.get_skill("to-tickets").filter(|s| s.enabled).map(|s| s.name));

    let skill_instructions = skill_name
        .as_deref()
        .and_then(|name| engine.store.get_skill(name))
        .map(|s| format!("\n\nApply skill `{}`:\n{}", s.name, s.prompt))
        .unwrap_or_default();

    let system = format!(
        "You are an engineering planner for project '{}'. Break the user's request into vertical-slice tasks with DAG blocking dependencies. Return ONLY valid JSON matching:\n{{\"tasks\":[{{\"temp_id\":\"t1\",\"title\":\"...\",\"description\":\"...\",\"priority\":\"high|medium|low\",\"labels\":[\"...\"],\"acceptance_criteria\":[{{\"id\":\"ac1\",\"text\":\"...\",\"done\":false}}],\"blocked_by_temp_ids\":[]}}]}}{skill_instructions}",
        project.name
    );

    let model = p.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("auto");
    let body = json!({
        "model": model,
        "stream": false,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": p.prompt.trim() }
        ]
    });

    let opts = ChatOptions { project: Some(project_id), source: Some("task-generator".into()), ..Default::default() };

    let reply = engine
        .chat_completions_with_options(None, body, opts)
        .await
        .map_err(|e| GatewayError::BadGateway(format!("Task generation failed: {e}")))?;

    let raw = match reply {
        ChatReply::Json(v) => v["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string(),
        ChatReply::Stream(_) => String::new(),
    };

    let mut drafts = parse_generated_task_drafts(&raw).map_err(GatewayError::BadGateway)?;
    for d in &mut drafts {
        if d.target_repo.is_none() {
            d.target_repo = p.target_repo.clone();
        }
        if d.assignee_kind.is_none() {
            d.assignee_kind = p.default_assignee_kind.clone();
            d.assignee_id = p.default_assignee_id.clone();
        }
    }

    Ok(Json(json!({
        "drafts": drafts,
        "skill": skill_name,
        "count": drafts.len(),
    })))
}

// ---- #39: Optional 2-Way GitHub Issues Sync --------------------------------

#[derive(Deserialize, Default)]
pub struct SyncTasksGitHubPayload {
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    target_repo: Option<String>,
}

/// `POST /gateway/projects/:id/tasks/sync-github`
pub async fn handle_sync_tasks_github(
    State(engine): State<GatewayEngine>,
    Path(project_id): Path<String>,
    payload: Option<Json<SyncTasksGitHubPayload>>,
) -> Result<Json<Value>, GatewayError> {
    let p = payload.map(|Json(v)| v).unwrap_or_default();
    let project =
        engine.store.get_project(&project_id).ok_or_else(|| GatewayError::NotFound(format!("Project '{project_id}' not found")))?;
    let direction = p.direction.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("both");
    let res = eay_gateway_core::github::sync_project_tasks(
        &engine.store,
        &project_id,
        project.root.as_deref(),
        direction,
        p.repo.as_deref(),
        p.target_repo.as_deref(),
    )
    .await
    .map_err(GatewayError::BadRequest)?;
    emit_task_event(&engine, &project_id, "task_updated", "Synced tasks with GitHub Issues".into(), res.clone());
    Ok(Json(res))
}

// ---- #40: Deterministic Markdown Export to `.eay/tasks/` -------------------

/// `POST /gateway/projects/:id/tasks/export-footprint`
pub async fn handle_export_tasks_footprint(
    State(engine): State<GatewayEngine>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let project =
        engine.store.get_project(&project_id).ok_or_else(|| GatewayError::NotFound(format!("Project '{project_id}' not found")))?;
    let root = project.root.ok_or_else(|| GatewayError::BadRequest("This project has no folder".into()))?;
    let store = engine.store.clone();
    let res = tokio::task::spawn_blocking(move || store.export_tasks_to_footprint(&project_id, &root))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(res))
}

#[cfg(test)]
mod draft_parse_tests {
    use super::parse_generated_task_drafts;

    #[test]
    fn parses_fenced_json_and_strips_self_cycles() {
        let raw = r#"```json
{
  "tasks": [
    { "temp_id": "t1", "title": "Schema", "priority": "high", "blocked_by_temp_ids": ["t1", "unknown"] },
    { "temp_id": "t2", "title": "UI", "priority": "medium", "blocked_by_temp_ids": ["t1"] }
  ]
}
```"#;
        let drafts = parse_generated_task_drafts(raw).expect("parse drafts");
        assert_eq!(drafts.len(), 2);
        assert!(drafts[0].blocked_by_temp_ids.is_empty());
        assert_eq!(drafts[1].blocked_by_temp_ids, vec!["t1"]);
    }
}
