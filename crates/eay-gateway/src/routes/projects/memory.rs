use super::*;
use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::{json, Value};

/// `GET /gateway/projects/:id/footprint` returns local `.eay/` footprint info.
pub async fn handle_get_project_footprint(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let info = eay_gateway_core::workspace::get_footprint_info(std::path::Path::new(&root));
    Ok(Json(serde_json::to_value(info).map_err(|e| GatewayError::Internal(e.to_string()))?))
}

/// `POST /gateway/projects/:id/footprint/sync` flushes all sessions belonging to this project from SQLite to disk.
pub async fn handle_sync_project_footprint(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let project = engine.store.get_project(&id).ok_or_else(|| GatewayError::NotFound(format!("Project '{id}' not found")))?;
    let root_str = project.root.ok_or_else(|| GatewayError::BadRequest("This project has no folder".into()))?;
    let root = std::path::Path::new(&root_str);
    if !root.is_dir() {
        return Err(GatewayError::BadRequest(format!("Folder '{root_str}' does not exist on disk")));
    }

    let _ = eay_gateway_core::workspace::ensure_project_footprint(root, &project.name);

    let sessions = engine.store.list_sessions(1000);
    let mut synced = 0usize;
    for sess in sessions {
        if sess["project"].as_str() == Some(id.as_str()) {
            if let Some(sid) = sess["id"].as_str() {
                let msgs = engine.store.get_session_messages(sid);
                let title = engine.store.session_title(sid);
                let team = engine.store.session_team(sid);
                if eay_gateway_core::workspace::flush_session_to_disk(root, sid, title.as_deref(), team.as_deref(), &msgs).is_ok() {
                    synced += 1;
                }
            }
        }
    }

    let info = eay_gateway_core::workspace::get_footprint_info(root);
    Ok(Json(json!({
        "status": "ok",
        "synced_sessions": synced,
        "footprint": info,
    })))
}

// ---- Project Memory (.eay/memory.md) & File Checkpoints (refs/eay/checkpoints/*) ----

#[derive(Deserialize)]
pub struct SaveMemoryPayload {
    content: String,
}

#[derive(Deserialize)]
pub struct AppendMemoryPayload {
    #[serde(default)]
    title: Option<String>,
    note: String,
}

/// `GET /gateway/projects/:id/memory` returns `.eay/memory.md` content (empty string if missing).
pub async fn handle_get_project_memory(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let path = std::path::Path::new(&root).join(eay_gateway_core::workspace::EAY_DIR).join(eay_gateway_core::workspace::MEMORY_FILE);
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    Ok(Json(json!({
        "exists": path.is_file(),
        "path": path.to_string_lossy(),
        "bytes": content.len(),
        "content": content,
    })))
}

/// `PUT /gateway/projects/:id/memory` overwrites `.eay/memory.md`.
pub async fn handle_put_project_memory(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<SaveMemoryPayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let bytes =
        eay_gateway_core::workspace::save_project_memory(std::path::Path::new(&root), &p.content).map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "status": "ok", "bytes": bytes, "content": p.content })))
}

/// `POST /gateway/projects/:id/memory/append` appends a pinned note to `.eay/memory.md`.
pub async fn handle_append_project_memory(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<AppendMemoryPayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let updated = eay_gateway_core::workspace::append_project_memory_note(std::path::Path::new(&root), p.title.as_deref(), &p.note)
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "status": "ok", "bytes": updated.len(), "content": updated })))
}

#[derive(Deserialize, Default)]
pub struct CheckpointsQuery {
    session_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize, Default)]
pub struct CreateCheckpointPayload {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    message_id: Option<String>,
}

/// `GET /gateway/projects/:id/checkpoints` lists recent Git file checkpoints.
pub async fn handle_list_project_checkpoints(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<CheckpointsQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let session_filter = q.session_id;
    let checkpoints =
        tokio::task::spawn_blocking(move || eay_gateway_core::workspace::list_checkpoints(&root, session_filter.as_deref(), limit))
            .await
            .map_err(|e| GatewayError::Internal(e.to_string()))?
            .unwrap_or_default();
    Ok(Json(json!({ "checkpoints": checkpoints })))
}

/// `POST /gateway/projects/:id/checkpoints` snapshots the working tree into `refs/eay/checkpoints/<id>`.
pub async fn handle_create_project_checkpoint(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    payload: Option<Json<CreateCheckpointPayload>>,
) -> Result<Json<Value>, GatewayError> {
    let p = payload.map(|Json(v)| v).unwrap_or_default();
    let root = project_root(&engine, &id)?;
    let checkpoint = tokio::task::spawn_blocking(move || {
        eay_gateway_core::workspace::create_checkpoint(&root, p.label.as_deref(), p.session_id.as_deref(), p.message_id.as_deref())
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?
    .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "checkpoint": checkpoint })))
}

/// `POST /gateway/projects/:id/checkpoints/:checkpoint_id/restore` restores the working tree to a checkpoint.
pub async fn handle_restore_project_checkpoint(
    State(engine): State<GatewayEngine>,
    Path((id, checkpoint_id)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let restored = tokio::task::spawn_blocking(move || eay_gateway_core::workspace::restore_checkpoint(&root, &checkpoint_id))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "status": "ok", "checkpoint": restored })))
}
