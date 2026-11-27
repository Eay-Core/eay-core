//! GitHub integration admin routes (`/gateway/integrations/github/*` & `/gateway/projects/:id/github`).

use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use eay_gateway_core::github;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct ConnectTokenPayload {
    token: String,
    #[serde(default)]
    auth_method: Option<String>,
}

#[derive(Deserialize)]
pub struct DeviceStartPayload {
    #[serde(default)]
    client_id: Option<String>,
}

#[derive(Deserialize)]
pub struct DevicePollPayload {
    device_code: String,
    #[serde(default)]
    client_id: Option<String>,
}

#[derive(Deserialize)]
pub struct ListReposQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    page: Option<u32>,
}

#[derive(Deserialize)]
pub struct CloneRepoPayload {
    full_name: String,
    destination_parent: String,
    #[serde(default)]
    folder_name: Option<String>,
    #[serde(default = "default_true")]
    create_project: bool,
}

fn default_true() -> bool {
    true
}

pub async fn handle_github_status(State(engine): State<GatewayEngine>) -> Json<Value> {
    Json(json!(github::status(&engine.store)))
}

pub async fn handle_github_connect(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<ConnectTokenPayload>,
) -> Result<Json<Value>, GatewayError> {
    let method = payload.auth_method.as_deref().unwrap_or("pat");
    let st = github::connect_with_token(&engine.store, &payload.token, method).await.map_err(GatewayError::BadRequest)?;
    Ok(Json(json!(st)))
}

pub async fn handle_github_import_cli(State(engine): State<GatewayEngine>) -> Result<Json<Value>, GatewayError> {
    let st = github::import_from_gh_cli(&engine.store).await.map_err(GatewayError::BadRequest)?;
    Ok(Json(json!(st)))
}

pub async fn handle_github_device_start(Json(payload): Json<DeviceStartPayload>) -> Result<Json<Value>, GatewayError> {
    let started = github::start_device_flow(payload.client_id.as_deref()).await.map_err(GatewayError::BadRequest)?;
    Ok(Json(json!(started)))
}

pub async fn handle_github_device_poll(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<DevicePollPayload>,
) -> Result<Json<Value>, GatewayError> {
    let polled = github::poll_device_flow(&engine.store, payload.client_id.as_deref(), &payload.device_code)
        .await
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(polled))
}

pub async fn handle_github_disconnect(State(engine): State<GatewayEngine>) -> Result<Json<Value>, GatewayError> {
    github::disconnect(&engine.store).map_err(GatewayError::Internal)?;
    Ok(Json(json!({ "ok": true, "github": github::status(&engine.store) })))
}

pub async fn handle_github_repos(
    State(engine): State<GatewayEngine>,
    Query(q): Query<ListReposQuery>,
) -> Result<Json<Value>, GatewayError> {
    let repos = github::list_repos(&engine.store, q.q.as_deref(), q.page.unwrap_or(1)).await.map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "repos": repos })))
}

pub async fn handle_github_clone(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<CloneRepoPayload>,
) -> Result<Json<Value>, GatewayError> {
    let cloned_path = github::clone_repo(&engine.store, &payload.full_name, &payload.destination_parent, payload.folder_name.as_deref())
        .await
        .map_err(GatewayError::BadRequest)?;

    let project = if payload.create_project {
        let name = payload
            .folder_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| payload.full_name.split('/').nth(1))
            .unwrap_or("github-project");
        let metadata = json!({ "github_repo": payload.full_name });
        let created = engine.store.save_project(None, name, "", &metadata, Some(&cloned_path)).map_err(GatewayError::Internal)?;
        Some(created)
    } else {
        None
    };

    Ok(Json(json!({
        "ok": true,
        "path": cloned_path,
        "project": project,
    })))
}

pub async fn handle_project_github(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let project = engine.store.get_project(&id).ok_or_else(|| GatewayError::NotFound(format!("Project '{id}' not found")))?;
    let Some(root) = project.root.as_deref().filter(|r| !r.is_empty()) else {
        return Ok(Json(json!({
            "connected": github::status(&engine.store).connected,
            "detected": false,
            "repo": null,
            "repos": [],
            "pull_requests": [],
            "issues": [],
            "workflow_runs": [],
        })));
    };
    let summary = github::project_github_summary(&engine.store, root).await.map_err(GatewayError::BadRequest)?;
    Ok(Json(summary))
}
