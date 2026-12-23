//! HTTP routes for project-scoped Tasks & Tickets (`/gateway/projects/:id/tasks*`).

use super::inference::resolve_app;
use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::{
    engine::GatewayEngine,
    store::{CreateTaskInput, UpdateTaskPatch},
};
use serde::Deserialize;
use serde_json::{json, Value};

mod integrations;
mod review;
mod run;
pub use integrations::*;
pub use review::*;
pub use run::*;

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

#[cfg(test)]
mod tests;
