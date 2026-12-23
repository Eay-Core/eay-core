use super::*;
use crate::error::GatewayError;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use eay_gateway_core::{
    engine::{ChatOptions, ChatReply, GatewayEngine},
    store::CreateTaskInput,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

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

pub(super) fn parse_generated_task_drafts(raw_text: &str) -> Result<Vec<CreateTaskInput>, String> {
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
    headers: HeaderMap,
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

    let opts = ChatOptions {
        project: Some(project_id),
        mcp_allowed: true, // an admin route
        source: Some("task-generator".into()),
        app: resolve_app(&headers, None),
        ..Default::default()
    };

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
