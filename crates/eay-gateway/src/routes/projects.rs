//! Projects: an app's container for keys, teams, sessions and usage.

use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct SaveProjectPayload {
    name: String,
    #[serde(default)]
    instructions: String,
    /// Anything the app wants to keep with the project (a repo path, a customer id…). A JSON object.
    #[serde(default)]
    metadata: Value,
    /// Absolute folder the project works in; its requests get file tools confined to it.
    #[serde(default)]
    root: Option<String>,
    /// Create `root` if it does not exist yet (a new project) instead of requiring an existing folder.
    #[serde(default)]
    create: bool,
}

impl SaveProjectPayload {
    fn root(&self) -> Result<Option<String>, GatewayError> {
        let root = self.root.as_deref().map(str::trim).filter(|r| !r.is_empty());
        root.map(|r| eay_gateway_core::workspace::prepare_root(r, self.create)).transpose().map_err(GatewayError::BadRequest)
    }
}

pub async fn handle_list_projects(State(engine): State<GatewayEngine>) -> Json<Value> {
    Json(json!({ "projects": engine.store.list_projects() }))
}

pub async fn handle_create_project(
    State(engine): State<GatewayEngine>,
    Json(p): Json<SaveProjectPayload>,
) -> Result<Json<Value>, GatewayError> {
    let root = p.root()?;
    let project =
        engine.store.save_project(None, &p.name, &p.instructions, &p.metadata, root.as_deref()).map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "project": project })))
}

pub async fn handle_put_project(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<SaveProjectPayload>,
) -> Result<Json<Value>, GatewayError> {
    if engine.store.get_project(&id).is_none() {
        return Err(GatewayError::NotFound(format!("Project '{id}' not found")));
    }
    let root = p.root()?;
    let project =
        engine.store.save_project(Some(&id), &p.name, &p.instructions, &p.metadata, root.as_deref()).map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "project": project })))
}

/// The project, plus what belongs to it: keys (prefix only), teams and sessions.
pub async fn handle_get_project(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let project = engine.store.get_project(&id).ok_or_else(|| GatewayError::NotFound(format!("Project '{id}' not found")))?;
    let keys: Vec<Value> = engine
        .store
        .list_virtual_keys()
        .into_iter()
        .filter(|k| k.project.as_deref() == Some(id.as_str()))
        .map(|k| json!({ "id": k.id, "name": k.name, "key_prefix": k.key_prefix, "enabled": k.enabled }))
        .collect();
    let teams: Vec<_> = engine.store.list_teams().into_iter().filter(|t| t.project.as_deref() == Some(id.as_str())).collect();
    let sessions: Vec<Value> =
        engine.store.list_sessions(1000).into_iter().filter(|s| s["project"].as_str() == Some(id.as_str())).collect();
    let footprint = project.root.as_ref().map(|r| eay_gateway_core::workspace::get_footprint_info(std::path::Path::new(r)));
    Ok(Json(json!({ "project": project, "keys": keys, "teams": teams, "sessions": sessions, "footprint": footprint })))
}

/// Deleting a project keeps its keys, teams, sessions and usage; they just stop belonging to it.
pub async fn handle_delete_project(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let deleted = engine.store.delete_project(&id).map_err(GatewayError::Internal)?;
    Ok(Json(json!({ "status": if deleted { "deleted" } else { "not_found" } })))
}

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

fn project_root(engine: &GatewayEngine, id: &str) -> Result<String, GatewayError> {
    let project = engine.store.get_project(id).ok_or_else(|| GatewayError::NotFound(format!("Project '{id}' not found")))?;
    project.root.ok_or_else(|| GatewayError::BadRequest("This project has no folder".into()))
}

#[derive(Deserialize)]
pub struct UsageQuery {
    /// Days of history; omit for all time.
    days: Option<u32>,
}

pub async fn handle_project_usage(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<Value>, GatewayError> {
    if engine.store.get_project(&id).is_none() {
        return Err(GatewayError::NotFound(format!("Project '{id}' not found")));
    }
    let since = q.days.map_or(0.0, |d| eay_gateway_core::store::now() - f64::from(d.max(1)) * 86_400.0);
    let mut usage = engine.store.project_usage(&id, since);
    usage["cortex_comparison"] = engine.store.cortex_comparison(&id, since);
    Ok(Json(usage))
}

#[derive(Deserialize)]
pub struct LinkPayload {
    /// `prj_…`, or null to remove the link.
    project: Option<String>,
}

/// `PUT /gateway/keys/:id/project` and `PUT /gateway/teams/:id/project`.
pub async fn handle_link_key(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<LinkPayload>,
) -> Result<Json<Value>, GatewayError> {
    link(&engine, "keys", &id, p.project.as_deref())
}

pub async fn handle_link_team(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<LinkPayload>,
) -> Result<Json<Value>, GatewayError> {
    link(&engine, "teams", &id, p.project.as_deref())
}

fn link(engine: &GatewayEngine, kind: &str, id: &str, project: Option<&str>) -> Result<Json<Value>, GatewayError> {
    let project = project.map(str::trim).filter(|p| !p.is_empty());
    engine.store.set_project_link(kind, id, project).map_err(|e| {
        if e.contains("not found") || e.starts_with("No ") {
            GatewayError::NotFound(e)
        } else {
            GatewayError::BadRequest(e)
        }
    })?;
    Ok(Json(json!({ "id": id, "project": project })))
}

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

#[derive(Deserialize)]
pub struct PtyQuery {
    cwd: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

/// `GET /gateway/projects/:id/pty` (WebSocket) attaches to a real login shell started in the
/// project folder. Client sends text JSON `{"type":"input","data"}` / `{"type":"resize","cols","rows"}`;
/// server sends binary output frames and a final text `{"type":"exit","code"}`.
pub async fn handle_project_pty(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<PtyQuery>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> Result<Response, GatewayError> {
    let root = project_root(&engine, &id)?;
    let (pty, reader, writer) = eay_gateway_core::workspace::spawn_pty(&root, q.cwd.as_deref(), q.cols.unwrap_or(80), q.rows.unwrap_or(24))
        .map_err(GatewayError::BadRequest)?;
    Ok(ws.on_upgrade(move |socket| run_pty_socket(socket, pty, reader, writer)))
}

async fn run_pty_socket(
    socket: axum::extract::ws::WebSocket,
    mut pty: eay_gateway_core::workspace::PtyHandle,
    mut reader: Box<dyn std::io::Read + Send>,
    mut writer: Box<dyn std::io::Write + Send>,
) {
    use axum::extract::ws::Message;
    use futures::{SinkExt, StreamExt};

    let (mut tx, mut rx) = socket.split();
    // PTY I/O is blocking, so each direction gets its own thread.
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(bytes) = in_rx.recv() {
            if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    });

    loop {
        tokio::select! {
            out = out_rx.recv() => match out {
                Some(bytes) => if tx.send(Message::Binary(bytes)).await.is_err() { break },
                None => {
                    // Output closed: the shell exited. Give it a moment to be reaped for the code.
                    let mut code = None;
                    for _ in 0..20 {
                        code = pty.exit_code();
                        if code.is_some() { break }
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    let _ = tx.send(Message::Text(json!({ "type": "exit", "code": code }).to_string())).await;
                    let _ = tx.close().await;
                    break;
                }
            },
            msg = rx.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    match v["type"].as_str() {
                        Some("input") => {
                            if let Some(d) = v["data"].as_str() {
                                let _ = in_tx.send(d.as_bytes().to_vec());
                            }
                        }
                        Some("resize") => {
                            let n = |k: &str| v[k].as_u64().and_then(|x| u16::try_from(x).ok());
                            if let (Some(c), Some(r)) = (n("cols"), n("rows")) {
                                let _ = pty.resize(c, r);
                            }
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Binary(b))) => { let _ = in_tx.send(b); }
                Some(Ok(_)) => {}
                _ => break,
            }
        }
    }
    pty.kill();
}
