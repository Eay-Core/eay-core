use super::*;
use crate::error::GatewayError;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use eay_gateway_core::{
    engine::{ChatOptions, ChatReply, GatewayEngine},
    store::{ProjectTaskRecord, UpdateTaskPatch},
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize, Default)]
pub struct RunTaskPayload {
    #[serde(default)]
    prompt_override: Option<String>,
    #[serde(default)]
    model_override: Option<String>,
}

pub(super) fn resolve_task_model(task: &ProjectTaskRecord, model_override: Option<&str>) -> (String, Option<String>) {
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

pub(super) fn build_task_prompt(task: &ProjectTaskRecord, extra: Option<&str>) -> String {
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

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Creates or updates a real `eay-workspace` chat session in `workspace_sessions` so the user
/// can inspect, follow, or continue a ticket run directly inside the Chat UI & Sidebar.
#[allow(clippy::too_many_arguments)]
pub(super) fn upsert_task_workspace_session(
    engine: &GatewayEngine,
    project_id: &str,
    task: &ProjectTaskRecord,
    session_id: &str,
    model: &str,
    team_id: Option<&str>,
    run_id: &str,
    user_prompt: Option<&str>,
    assistant_msg_id: &str,
    assistant_content: &str,
    is_streaming: bool,
) {
    let ts = now_ms();
    let mut session = engine.store.get_workspace_session(session_id).unwrap_or_else(|| {
        json!({
            "id": session_id,
            "title": format!("[{}] {}", task.key, task.title),
            "mode": "vibe",
            "model": model,
            "projectId": project_id,
            "teamId": team_id,
            "skills": if task.skills.is_empty() { vec!["*".to_string()] } else { task.skills.clone() },
            "mcpServers": [],
            "reasoningEffort": "medium",
            "redactSecrets": false,
            "maxContextChars": 0,
            "temperature": 0.2,
            "messages": [],
            "artifacts": [],
            "activeArtifactId": Value::Null,
            "createdAt": ts,
            "updatedAt": ts,
        })
    });

    if let Some(obj) = session.as_object_mut() {
        obj.insert("id".into(), json!(session_id));
        obj.insert("projectId".into(), json!(project_id));
        obj.insert("model".into(), json!(model));
        obj.insert("updatedAt".into(), json!(ts));
        if obj.get("title").and_then(Value::as_str).is_none_or(|t| t.trim().is_empty()) {
            obj.insert("title".into(), json!(format!("[{}] {}", task.key, task.title)));
        }
        let msgs = obj.entry("messages").or_insert_with(|| json!([]));
        if let Some(arr) = msgs.as_array_mut() {
            if let Some(prompt) = user_prompt {
                arr.push(json!({
                    "id": format!("msg_u_{run_id}"),
                    "role": "user",
                    "content": prompt,
                    "timestamp": ts,
                }));
            }
            let assistant_entry = json!({
                "id": assistant_msg_id,
                "role": "assistant",
                "content": assistant_content,
                "model": model,
                "timestamp": ts,
                "isStreaming": is_streaming,
                "runId": run_id,
            });
            if let Some(existing) = arr.iter_mut().find(|m| m.get("id").and_then(Value::as_str) == Some(assistant_msg_id)) {
                *existing = assistant_entry;
            } else {
                arr.push(assistant_entry);
            }
        }
    }

    let _ = engine.store.save_workspace_session(session_id, &session);
}

pub(super) fn dispatch_task_run(
    engine: GatewayEngine,
    project_id: String,
    task: ProjectTaskRecord,
    extra_prompt: Option<String>,
    model_override: Option<String>,
    app: Option<String>,
) -> Result<(ProjectTaskRecord, String, String), GatewayError> {
    if task.active_run_id.as_deref().is_some_and(|r| !r.is_empty()) {
        return Err(GatewayError::BadRequest(format!("Task {} already has an active run", task.key)));
    }

    // Prepare an isolated Git worktree (`.eay/worktrees/<KEY>`) when the project folder is a Git repo
    // so parallel ticket runs never collide with each other or the user's checked-out branch.
    let mut worktree_root_override: Option<String> = None;
    let mut resolved_branch_name: Option<String> = None;
    if let Some(root) = engine.store.get_project(&project_id).and_then(|p| p.root) {
        match eay_gateway_core::workspace::ensure_task_worktree(
            &root,
            task.target_repo.as_deref(),
            &task.key,
            &task.title,
            task.branch_name.as_deref(),
        ) {
            Ok(wt) => {
                worktree_root_override = Some(wt.worktree_path);
                resolved_branch_name = Some(wt.branch_name);
            }
            // Without Git there is nothing to isolate. Any other failure stops here: the agent would
            // otherwise edit the user's own checkout.
            Err(err) if err.contains("not a Git repository") => {}
            Err(err) => {
                return Err(GatewayError::BadRequest(format!("Could not prepare an isolated folder for {}: {err}", task.key)));
            }
        }
    }

    static RUN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let seq = RUN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let run_id = format!("run_{:x}_{:x}", nanos, seq);
    let session_id = task.session_id.clone().unwrap_or_else(|| format!("sess_{}", task.id));
    let (mut updated_task, task_run_id) =
        engine.store.start_task_run(&project_id, &task.id, &run_id, &session_id).map_err(map_store_err)?;
    if let Some(ref br) = resolved_branch_name {
        if updated_task.branch_name.as_deref() != Some(br.as_str()) {
            if let Ok(Some(patched)) = engine.store.update_task(
                &project_id,
                &task.id,
                &UpdateTaskPatch { branch_name: Some(Some(br.clone())), ..Default::default() },
            ) {
                updated_task = patched;
            }
        }
    }

    let (model, team) = resolve_task_model(&updated_task, model_override.as_deref());
    let prompt = build_task_prompt(&updated_task, extra_prompt.as_deref());
    let assistant_msg_id = format!("msg_a_{run_id}");

    // Register run in ActivityHub so it appears in Agent Tree & can be stopped via cancel_run.
    engine.activity.create_run_with(
        run_id.clone(),
        Some(session_id.clone()),
        format!("task:{}", updated_task.key),
        model.clone(),
        None,
        None,
    );

    // Mirror into workspace_sessions so the ticket run is immediately visible & openable in Chat.
    upsert_task_workspace_session(
        &engine,
        &project_id,
        &updated_task,
        &session_id,
        &model,
        team.as_deref(),
        &run_id,
        Some(&prompt),
        &assistant_msg_id,
        &format!(
            "⏳ Executing **{} — {}**…\n\nWatch live tool calls in the **Run** tab or **Agent Tree**, or click **Stop Run** at any time.",
            updated_task.key, updated_task.title
        ),
        true,
    );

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

    let task_id = updated_task.id.clone();
    let task_key = updated_task.key.clone();
    let task_snapshot = updated_task.clone();
    let skills = updated_task.skills.clone();
    let run_id_bg = run_id.clone();
    let session_id_bg = session_id.clone();
    let engine_bg = engine.clone();
    let project_id_bg = project_id;
    let model_bg = model;
    let team_bg = team;

    let handle = tokio::spawn(async move {
        let body = json!({
            "model": model_bg,
            "stream": false,
            "messages": [{ "role": "user", "content": prompt }],
        });
        let opts = ChatOptions {
            skills,
            session_id: Some(session_id_bg.clone()),
            mcp_allowed: true,
            run_id: Some(run_id_bg.clone()),
            agent_label: Some(format!("task:{task_key}")),
            team: team_bg.clone(),
            project: Some(project_id_bg.clone()),
            project_root_override: worktree_root_override,
            source: Some("task-runner".into()),
            app,
            ..Default::default()
        };

        match engine_bg.chat_completions_with_options(None, body, opts).await {
            Ok(ChatReply::Json(val)) => {
                let summary = val["choices"][0]["message"]["content"].as_str().unwrap_or("Completed task run.").trim().to_string();
                let _ = engine_bg.store.add_task_comment(&project_id_bg, &task_id, "agent", &model_bg, &summary);
                upsert_task_workspace_session(
                    &engine_bg,
                    &project_id_bg,
                    &task_snapshot,
                    &session_id_bg,
                    &model_bg,
                    team_bg.as_deref(),
                    &run_id_bg,
                    None,
                    &assistant_msg_id,
                    &summary,
                    false,
                );
                let _ = engine_bg.activity.finish_run(&run_id_bg, Some(summary.clone()), None);
                if let Ok(finished) =
                    engine_bg.store.finish_task_run(&project_id_bg, &task_id, &task_run_id, "succeeded", &summary, "in_review")
                {
                    emit_task_event(
                        &engine_bg,
                        &project_id_bg,
                        "task_run_finished",
                        format!("{} ready for review", finished.key),
                        json!({ "id": finished.id, "key": finished.key, "outcome": "succeeded", "status": finished.status, "session_id": session_id_bg }),
                    );
                    emit_task_event(
                        &engine_bg,
                        &project_id_bg,
                        "task_updated",
                        format!("{} moved to in_review", finished.key),
                        serde_json::to_value(&finished).unwrap_or_default(),
                    );
                }
            }
            Ok(ChatReply::Stream(_)) => {
                let summary = "Completed streamed run.";
                upsert_task_workspace_session(
                    &engine_bg,
                    &project_id_bg,
                    &task_snapshot,
                    &session_id_bg,
                    &model_bg,
                    team_bg.as_deref(),
                    &run_id_bg,
                    None,
                    &assistant_msg_id,
                    summary,
                    false,
                );
                let _ = engine_bg.activity.finish_run(&run_id_bg, Some(summary.to_string()), None);
                if let Ok(finished) =
                    engine_bg.store.finish_task_run(&project_id_bg, &task_id, &task_run_id, "succeeded", summary, "in_review")
                {
                    emit_task_event(
                        &engine_bg,
                        &project_id_bg,
                        "task_run_finished",
                        format!("{} ready for review", finished.key),
                        json!({ "id": finished.id, "key": finished.key, "outcome": "succeeded", "status": finished.status, "session_id": session_id_bg }),
                    );
                    emit_task_event(
                        &engine_bg,
                        &project_id_bg,
                        "task_updated",
                        format!("{} moved to in_review", finished.key),
                        serde_json::to_value(&finished).unwrap_or_default(),
                    );
                }
            }
            Err(err) => {
                let msg = format!("Agent run failed: {err}");
                let _ = engine_bg.store.add_task_comment(&project_id_bg, &task_id, "system", "gateway", &msg);
                upsert_task_workspace_session(
                    &engine_bg,
                    &project_id_bg,
                    &task_snapshot,
                    &session_id_bg,
                    &model_bg,
                    team_bg.as_deref(),
                    &run_id_bg,
                    None,
                    &assistant_msg_id,
                    &format!("❌ {msg}"),
                    false,
                );
                let _ = engine_bg.activity.finish_run(&run_id_bg, None, Some(msg.clone()));
                if let Ok(finished) = engine_bg.store.finish_task_run(&project_id_bg, &task_id, &task_run_id, "failed", &msg, "in_progress")
                {
                    emit_task_event(
                        &engine_bg,
                        &project_id_bg,
                        "task_run_finished",
                        format!("{} run failed", finished.key),
                        json!({ "id": finished.id, "key": finished.key, "outcome": "failed", "error": msg, "session_id": session_id_bg }),
                    );
                    emit_task_event(
                        &engine_bg,
                        &project_id_bg,
                        "task_updated",
                        format!("{} run failed", finished.key),
                        serde_json::to_value(&finished).unwrap_or_default(),
                    );
                }
            }
        }
    });

    engine.activity.attach_task(&run_id, handle.abort_handle());
    Ok((updated_task, run_id, session_id))
}

/// `POST /gateway/projects/:id/tasks/:task_id/cancel`
pub async fn handle_cancel_task(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let (updated, prev_run_id) = engine.store.cancel_task_run(&project_id, &task_id, "Cancelled by user").map_err(map_store_err)?;

    let aborted = prev_run_id.as_deref().is_some_and(|rid| engine.activity.cancel_run(rid));
    let _ = engine.store.add_task_comment(&project_id, &task_id, "system", "gateway", "Run stopped by user.");

    if let (Some(session_id), Some(rid)) = (updated.session_id.as_deref(), prev_run_id.as_deref()) {
        let (model, team) = resolve_task_model(&updated, None);
        let assistant_msg_id = format!("msg_a_{rid}");
        upsert_task_workspace_session(
            &engine,
            &project_id,
            &updated,
            session_id,
            &model,
            team.as_deref(),
            rid,
            None,
            &assistant_msg_id,
            "⏹ Run stopped by user.",
            false,
        );
    }

    emit_task_event(
        &engine,
        &project_id,
        "task_run_finished",
        format!("{} run stopped by user", updated.key),
        json!({ "id": updated.id, "key": updated.key, "outcome": "cancelled", "session_id": updated.session_id }),
    );
    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("{} run stopped", updated.key),
        serde_json::to_value(&updated).unwrap_or_default(),
    );

    Ok(Json(json!({ "task": updated, "aborted": aborted, "cancelled_run_id": prev_run_id })))
}

/// `POST /gateway/projects/:id/tasks/:task_id/run`
pub async fn handle_run_task(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Path((project_id, task_id)): Path<(String, String)>,
    payload: Option<Json<RunTaskPayload>>,
) -> Result<Json<Value>, GatewayError> {
    let p = payload.map(|Json(v)| v).unwrap_or_default();
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;
    let (task, run_id, session_id) =
        dispatch_task_run(engine, project_id, detail.task, p.prompt_override, p.model_override, resolve_app(&headers, None))?;
    Ok(Json(json!({ "task": task, "run_id": run_id, "session_id": session_id })))
}

/// `GET /gateway/projects/:id/tasks/:task_id/worktree`
pub async fn handle_get_task_worktree(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;
    let Some(root) = engine.store.get_project(&project_id).and_then(|pr| pr.root) else {
        return Ok(Json(json!({ "exists": false, "files": [], "diff": "" })));
    };
    let target_repo = detail.task.target_repo.clone();
    let key = detail.task.key.clone();
    let branch = detail.task.branch_name.clone();
    let info = tokio::task::spawn_blocking(move || {
        eay_gateway_core::workspace::inspect_task_worktree(&root, target_repo.as_deref(), &key, branch.as_deref())
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?
    .unwrap_or_else(|_| json!({ "exists": false, "files": [], "diff": "" }));
    Ok(Json(info))
}
