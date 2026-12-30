use super::*;
use crate::error::GatewayError;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use eay_gateway_core::{engine::GatewayEngine, store::UpdateTaskPatch};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
pub struct ApproveTaskPayload {
    #[serde(default)]
    commit_message: Option<String>,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default = "default_true")]
    merge_worktree: bool,
}

impl Default for ApproveTaskPayload {
    fn default() -> Self {
        Self { commit_message: None, comment: None, merge_worktree: true }
    }
}

#[derive(Deserialize, Default)]
pub struct CreateTaskPrPayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    commit_message: Option<String>,
}

#[derive(Deserialize)]
pub struct RequestChangesPayload {
    pub(crate) feedback: String,
}

/// How many tickets Auto-run may keep running at once, or `None` when it is off. The settings are in the
/// project's `metadata.tasks`; the names directly under `metadata` are the ones the first docs gave.
fn auto_run_cap(metadata: &Value) -> Option<usize> {
    let tasks = &metadata["tasks"];
    let enabled = tasks["auto_run_frontier"].as_bool().or(metadata["auto_run_frontier"].as_bool()).unwrap_or(false);
    let cap = tasks["max_concurrent_runs"].as_u64().or(metadata["max_concurrent_task_runs"].as_u64()).unwrap_or(2);
    enabled.then(|| cap.clamp(1, 5) as usize)
}

/// `POST /gateway/projects/:id/tasks/:task_id/approve`
pub async fn handle_approve_task(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
    Path((project_id, task_id)): Path<(String, String)>,
    payload: Option<Json<ApproveTaskPayload>>,
) -> Result<Json<Value>, GatewayError> {
    let p = payload.map(|Json(v)| v).unwrap_or_default();
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;

    let mut merge_info = json!({ "merged": false });
    if let Some(root) = engine.store.get_project(&project_id).and_then(|pr| pr.root) {
        if p.merge_worktree {
            let root_wt = root.clone();
            let repo_wt = detail.task.target_repo.clone();
            let key_wt = detail.task.key.clone();
            let title_wt = detail.task.title.clone();
            let msg_wt = p.commit_message.clone();
            match tokio::task::spawn_blocking(move || {
                eay_gateway_core::workspace::merge_and_remove_task_worktree(
                    &root_wt,
                    repo_wt.as_deref(),
                    &key_wt,
                    &title_wt,
                    msg_wt.as_deref(),
                )
            })
            .await
            .map_err(|e| GatewayError::Internal(e.to_string()))?
            {
                Ok(val) => {
                    merge_info = val;
                }
                Err(err) if err.contains("not a Git repository") => {}
                Err(err) => return Err(GatewayError::BadRequest(err)),
            }
        }

        if !merge_info["merged"].as_bool().unwrap_or(false) {
            if let Some(msg) = p.commit_message.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let repo = detail.task.target_repo.clone();
                let msg_owned = msg.to_string();
                let _ = tokio::task::spawn_blocking(move || {
                    eay_gateway_core::workspace::git_action(&root, "commit", &[], Some(&msg_owned), true, None, None, None, repo.as_deref())
                })
                .await;
            }
        }
    }

    if let Some(note) = p.comment.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = engine.store.add_task_comment(&project_id, &task_id, "user", "reviewer", note);
    }
    if merge_info["merged"].as_bool().unwrap_or(false) {
        let br = merge_info["branch"].as_str().unwrap_or("");
        let into = merge_info["into"].as_str().unwrap_or("main");
        let _ = engine.store.add_task_comment(
            &project_id,
            &task_id,
            "system",
            "git",
            &format!("Merged isolated worktree branch `{br}` into `{into}` and cleaned up `.eay/worktrees/{}`.", detail.task.key),
        );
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
    if let Some(cap) = engine.store.get_project(&project_id).and_then(|p| auto_run_cap(&p.metadata)) {
        let slots = cap.saturating_sub(engine.store.count_active_task_runs(&project_id));
        let frontier = engine.store.list_frontier_tasks(&project_id).unwrap_or_default();
        for candidate in frontier.into_iter().filter(|t| t.assignee_kind != "none").take(slots) {
            let (id, key) = (candidate.id.clone(), candidate.key.clone());
            match dispatch_task_run(engine.clone(), project_id.clone(), candidate, None, None, resolve_app(&headers, None)) {
                Ok(_) => auto_dispatched.push(key),
                Err(err) => {
                    let _ =
                        engine.store.add_task_comment(&project_id, &id, "system", "gateway", &format!("Auto-run could not start: {err}"));
                }
            }
        }
    }

    Ok(Json(json!({ "task": approved, "merge": merge_info, "auto_dispatched": auto_dispatched })))
}

/// `POST /gateway/projects/:id/tasks/:task_id/create-pr`
pub async fn handle_create_task_pr(
    State(engine): State<GatewayEngine>,
    Path((project_id, task_id)): Path<(String, String)>,
    payload: Option<Json<CreateTaskPrPayload>>,
) -> Result<Json<Value>, GatewayError> {
    let p = payload.map(|Json(v)| v).unwrap_or_default();
    let detail = engine
        .store
        .get_task_detail(&project_id, &task_id)
        .map_err(map_store_err)?
        .ok_or_else(|| GatewayError::NotFound(format!("Task '{task_id}' not found")))?;
    let root = engine
        .store
        .get_project(&project_id)
        .and_then(|pr| pr.root)
        .ok_or_else(|| GatewayError::BadRequest("Project has no folder configured".into()))?;

    let token = eay_gateway_core::github::get_stored_token(&engine.store);
    let target_repo = detail.task.target_repo.clone();
    let key = detail.task.key.clone();
    let title_for_commit = detail.task.title.clone();
    let commit_msg = p.commit_message.clone();

    let (owner_repo, head_branch, detected_base) = tokio::task::spawn_blocking(move || {
        eay_gateway_core::workspace::push_task_worktree(
            &root,
            target_repo.as_deref(),
            &key,
            &title_for_commit,
            commit_msg.as_deref(),
            token.as_deref(),
        )
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?
    .map_err(GatewayError::BadRequest)?;

    let pr_title = p
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("{}: {}", detail.task.key, detail.task.title));

    let default_body = {
        let mut b = format!("Automated PR for task **{} — {}**.\n\n", detail.task.key, detail.task.title);
        if !detail.task.description.trim().is_empty() {
            b.push_str(&format!("## Summary\n{}\n\n", detail.task.description.trim()));
        }
        if !detail.task.acceptance_criteria.is_empty() {
            b.push_str("## Acceptance Criteria\n");
            for ac in &detail.task.acceptance_criteria {
                b.push_str(&format!("- [{}] {}\n", if ac.done { "x" } else { " " }, ac.text));
            }
        }
        b
    };
    let pr_body = p.body.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&default_body);
    let base_branch = p.base.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&detected_base);

    let pr = eay_gateway_core::github::create_pull_request(
        &engine.store,
        &owner_repo,
        &pr_title,
        Some(pr_body),
        &head_branch,
        base_branch,
        p.draft,
    )
    .await
    .map_err(GatewayError::BadRequest)?;

    let pr_url = pr["html_url"].as_str().unwrap_or("");
    let pr_num = pr["number"].as_u64().unwrap_or(0);
    if !pr_url.is_empty() {
        let _ = engine.store.add_task_comment(
            &project_id,
            &task_id,
            "system",
            "github",
            &format!("Opened GitHub Pull Request [#{pr_num}]({pr_url}) (`{head_branch}` → `{base_branch}`)."),
        );
    }

    emit_task_event(
        &engine,
        &project_id,
        "task_updated",
        format!("Opened PR #{pr_num} for {}", detail.task.key),
        json!({ "id": detail.task.id, "key": detail.task.key, "pr_url": pr_url, "pr_number": pr_num }),
    );

    Ok(Json(pr))
}

/// `POST /gateway/projects/:id/tasks/:task_id/request-changes`
pub async fn handle_request_task_changes(
    State(engine): State<GatewayEngine>,
    headers: HeaderMap,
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
    let (task, run_id, session_id) =
        dispatch_task_run(engine, project_id, detail.task, Some(feedback.to_string()), None, resolve_app(&headers, None))?;
    Ok(Json(json!({ "task": task, "run_id": run_id, "session_id": session_id })))
}

// ---- #38: Skill-Driven AI Ticket Draft Generation --------------------------
