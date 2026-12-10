use super::*;
use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
pub struct DirsQuery {
    path: Option<String>,
}

/// `GET /gateway/fs/dirs?path=` lists subfolders so a browser UI can pick a project folder.
pub async fn handle_list_dirs(Query(q): Query<DirsQuery>) -> Result<Json<Value>, GatewayError> {
    eay_gateway_core::workspace::list_dirs(q.path.as_deref()).map(Json).map_err(GatewayError::BadRequest)
}

/// `GET /gateway/projects/:id/files?path=` lists a folder in the project, or returns a file's text.
pub async fn handle_project_files(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<DirsQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let rel = q.path.unwrap_or_default();
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::browse(&root, &rel))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct WriteFilePayload {
    path: Option<String>,
    content: String,
}

/// `PUT /gateway/projects/:id/files?path=` saves edited file content confined to the project root.
pub async fn handle_write_project_file(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<DirsQuery>,
    Json(p): Json<WriteFilePayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let rel = p.path.or(q.path).unwrap_or_default();
    if rel.trim().is_empty() {
        return Err(GatewayError::BadRequest("path is required".into()));
    }
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::write_text_file(&root, &rel, &p.content))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

/// `GET /gateway/projects/:id/files/raw?path=` streams raw bytes for binary assets (images, PDFs).
pub async fn handle_project_file_raw(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<DirsQuery>,
) -> Result<Response, GatewayError> {
    let root = project_root(&engine, &id)?;
    let rel = q.path.unwrap_or_default();
    let (bytes, mime) = tokio::task::spawn_blocking(move || eay_gateway_core::workspace::read_raw_file(&root, &rel))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map_err(GatewayError::BadRequest)?;
    let mut resp = bytes.into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    Ok(resp)
}

/// `GET /gateway/projects/:id/changes` returns real working-tree git status & line stats.
pub async fn handle_project_changes(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::git_changes(&root))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

/// `GET /gateway/projects/:id/diff?path=` returns unified diff & HEAD vs working-tree snapshot.
pub async fn handle_project_diff(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<DirsQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let rel = q.path.unwrap_or_default();
    if rel.trim().is_empty() {
        return Err(GatewayError::BadRequest("path is required".into()));
    }
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::git_file_diff(&root, &rel))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct GitActionPayload {
    action: String,
    #[serde(default)]
    paths: Vec<String>,
    message: Option<String>,
    #[serde(default)]
    stage_all: bool,
    branch: Option<String>,
    commit: Option<String>,
    limit: Option<u32>,
    #[serde(default)]
    repo: Option<String>,
}

/// `POST /gateway/projects/:id/git` runs safe structured git actions (stage, unstage, discard,
/// commit, push, pull, branches, checkout, create_branch, log, show_commit, stash, stash_pop,
/// stash_list, diff_summary).
pub async fn handle_project_git(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<GitActionPayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    tokio::task::spawn_blocking(move || {
        eay_gateway_core::workspace::git_action(
            &root,
            &p.action,
            &p.paths,
            p.message.as_deref(),
            p.stage_all,
            p.branch.as_deref(),
            p.commit.as_deref(),
            p.limit,
            p.repo.as_deref(),
        )
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?
    .map(Json)
    .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct TerminalExecPayload {
    command: String,
    cwd: Option<String>,
    timeout_secs: Option<u64>,
}

/// `POST /gateway/projects/:id/terminal` runs a shell command confined to the project folder.
pub async fn handle_project_terminal(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<TerminalExecPayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    eay_gateway_core::workspace::exec_terminal(&root, &p.command, p.cwd.as_deref(), p.timeout_secs)
        .await
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct DeleteFileQuery {
    path: Option<String>,
    #[serde(default)]
    recursive: bool,
}

/// `DELETE /gateway/projects/:id/files?path=&recursive=` deletes a file or folder inside the project root.
pub async fn handle_delete_project_file(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<DeleteFileQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    let rel = q.path.unwrap_or_default();
    if rel.trim().is_empty() {
        return Err(GatewayError::BadRequest("path is required".into()));
    }
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::delete_entry(&root, &rel, q.recursive))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct RenameFilePayload {
    from: String,
    to: String,
}

/// `PATCH /gateway/projects/:id/files` renames or moves a file/folder inside the project root.
pub async fn handle_rename_project_file(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<RenameFilePayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::rename_entry(&root, &p.from, &p.to))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct MkdirPayload {
    path: String,
}

/// `POST /gateway/projects/:id/mkdir` creates a folder (and parents) inside the project root.
pub async fn handle_mkdir_project(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<MkdirPayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::create_dir(&root, &p.path))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct SearchFilesQuery {
    q: String,
    path: Option<String>,
    #[serde(default)]
    case_insensitive: bool,
    limit: Option<usize>,
}

/// `GET /gateway/projects/:id/search?q=&path=&case_insensitive=` searches text across project files.
pub async fn handle_search_project_files(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<SearchFilesQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    tokio::task::spawn_blocking(move || {
        eay_gateway_core::workspace::search_text(&root, &q.q, q.path.as_deref(), q.case_insensitive, q.limit)
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?
    .map(Json)
    .map_err(GatewayError::BadRequest)
}

#[derive(Deserialize)]
pub struct FileIndexQuery {
    q: Option<String>,
    limit: Option<usize>,
}

/// `GET /gateway/projects/:id/files/index?q=&limit=` recursively lists all relative file paths for `@file` mentions.
pub async fn handle_project_files_index(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<FileIndexQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = project_root(&engine, &id)?;
    tokio::task::spawn_blocking(move || eay_gateway_core::workspace::list_all_files(&root, q.q.as_deref(), q.limit))
        .await
        .map_err(|e| GatewayError::Internal(e.to_string()))?
        .map(Json)
        .map_err(GatewayError::BadRequest)
}
