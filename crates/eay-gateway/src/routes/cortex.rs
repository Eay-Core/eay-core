//! Project Cortex HTTP API (`/gateway/projects/:id/cortex/…`). See `docs/specs/project-cortex.md`.

use crate::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::cortex::{self, KnowledgeInput};
use eay_gateway_core::engine::{ChatOptions, ChatReply, GatewayEngine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;

fn root_of(engine: &GatewayEngine, id: &str) -> Result<PathBuf, GatewayError> {
    let project = engine.store.get_project(id).ok_or_else(|| GatewayError::NotFound(format!("Project '{id}' not found")))?;
    let root = project.root.ok_or_else(|| GatewayError::BadRequest("This project has no folder".into()))?;
    let path = PathBuf::from(&root);
    if !path.is_dir() {
        return Err(GatewayError::BadRequest(format!("Folder '{root}' does not exist on disk")));
    }
    Ok(path)
}

/// Runs blocking file work (map walks, Markdown IO) off the async runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, GatewayError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| GatewayError::Internal(e.to_string()))?.map_err(GatewayError::BadRequest)
}

fn emit(engine: &GatewayEngine, project_id: &str, phase: &str, message: String, target: Option<&str>) {
    engine.activity.emit_phase(project_id, None, Some("cortex"), phase, message, target, None);
}

fn status_json(root: &std::path::Path) -> Value {
    let settings = cortex::load_settings(root);
    let map = cortex::load_map(root);
    let knowledge = cortex::list_knowledge(root);
    let core = cortex::render_core(root, settings.core_budget_tokens);
    json!({
        "enabled": settings.enabled,
        "settings": settings,
        "map": map.as_ref().map(|m| json!({ "files": m.files.len(), "symbols": m.symbol_count(), "built_at": m.built_at })),
        "knowledge": knowledge.len(),
        "stale_knowledge": knowledge.iter().filter(|k| k.stale).count(),
        "proposals": cortex::list_proposals(root).len(),
        "core_tokens": cortex::estimate_tokens(&core),
        "summaries": cortex::estimate_summaries(root),
    })
}

/// `GET /gateway/projects/:id/cortex`
pub async fn handle_cortex_status(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    Ok(Json(blocking(move || Ok(status_json(&root))).await?))
}

/// `POST /gateway/projects/:id/cortex/rebuild` — full Map rebuild (+ one-time legacy migration).
pub async fn handle_cortex_rebuild(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let metadata = engine.store.get_project(&id).map(|p| p.metadata).unwrap_or_default();
    let (stats, migrated, status) = blocking(move || {
        let (_, stats) = cortex::rebuild_map(&root)?;
        let migrated = cortex::migrate_legacy_memory(&root, &metadata)?;
        Ok((stats, migrated, status_json(&root)))
    })
    .await?;
    emit(&engine, &id, "cortex_rebuilt", format!("Cortex rebuilt: {} files, {} parsed", stats.files, stats.parsed), None);
    Ok(Json(json!({ "status": "ok", "stats": stats, "migrated_knowledge": migrated, "cortex": status })))
}

/// `PATCH /gateway/projects/:id/cortex/settings`
pub async fn handle_cortex_settings(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let settings = blocking(move || cortex::update_settings(&root, &patch)).await?;
    emit(&engine, &id, "cortex_settings", format!("Cortex {}", if settings.enabled { "enabled" } else { "disabled" }), None);
    Ok(Json(serde_json::to_value(settings).map_err(|e| GatewayError::Internal(e.to_string()))?))
}

/// `GET /gateway/projects/:id/cortex/core` — the Core exactly as injected (after a Map refresh).
pub async fn handle_cortex_core(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    Ok(Json(
        blocking(move || {
            cortex::refresh_map(&root)?;
            let settings = cortex::load_settings(&root);
            let core = cortex::render_core(&root, settings.core_budget_tokens);
            Ok(json!({ "enabled": settings.enabled, "budget_tokens": settings.core_budget_tokens, "tokens": cortex::estimate_tokens(&core), "core": core }))
        })
        .await?,
    ))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    limit: Option<usize>,
}

/// `GET /gateway/projects/:id/cortex/search?q=`
pub async fn handle_cortex_search(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let hits = blocking(move || Ok(cortex::search(&root, &q.q, q.limit.unwrap_or(20)))).await?;
    Ok(Json(json!({ "hits": hits })))
}

#[derive(Deserialize, Default)]
pub struct GraphQuery {
    level: Option<String>,
    focus: Option<String>,
}

/// `GET /gateway/projects/:id/cortex/graph?level=folder|file&focus=<path>`
pub async fn handle_cortex_graph(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<GraphQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let level = q.level.unwrap_or_else(|| "folder".to_string());
    let focus = q.focus;
    let graph = blocking(move || cortex::build_graph(&root, &level, focus.as_deref())).await?;
    Ok(Json(serde_json::to_value(graph).map_err(|e| GatewayError::Internal(e.to_string()))?))
}

/// `GET /gateway/projects/:id/cortex/knowledge`
pub async fn handle_list_knowledge(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    Ok(Json(json!({ "entries": blocking(move || Ok(cortex::list_knowledge(&root))).await? })))
}

/// `POST /gateway/projects/:id/cortex/knowledge`
pub async fn handle_create_knowledge(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(input): Json<KnowledgeInput>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let entry = blocking(move || cortex::save_knowledge(&root, None, &input, None)).await?;
    emit(&engine, &id, "cortex_knowledge_created", format!("Knowledge added: {}", entry.title), Some(&entry.id));
    Ok(Json(serde_json::to_value(entry).map_err(|e| GatewayError::Internal(e.to_string()))?))
}

/// `GET /gateway/projects/:id/cortex/knowledge/:entry`
pub async fn handle_get_knowledge(
    State(engine): State<GatewayEngine>,
    Path((id, entry)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let found = blocking(move || cortex::get_knowledge(&root, &entry)).await?;
    found.map(|e| Json(json!(e))).ok_or_else(|| GatewayError::NotFound("Knowledge entry not found".into()))
}

/// `PUT /gateway/projects/:id/cortex/knowledge/:entry`
pub async fn handle_put_knowledge(
    State(engine): State<GatewayEngine>,
    Path((id, entry)): Path<(String, String)>,
    Json(input): Json<KnowledgeInput>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let saved = blocking(move || cortex::save_knowledge(&root, Some(&entry), &input, None)).await?;
    emit(&engine, &id, "cortex_knowledge_updated", format!("Knowledge updated: {}", saved.title), Some(&saved.id));
    Ok(Json(json!(saved)))
}

/// `DELETE /gateway/projects/:id/cortex/knowledge/:entry`
pub async fn handle_delete_knowledge(
    State(engine): State<GatewayEngine>,
    Path((id, entry)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let target = entry.clone();
    if !blocking(move || cortex::delete_knowledge(&root, &target)).await? {
        return Err(GatewayError::NotFound("Knowledge entry not found".into()));
    }
    emit(&engine, &id, "cortex_knowledge_deleted", format!("Knowledge deleted: {entry}"), Some(&entry));
    Ok(Json(json!({ "deleted": entry })))
}

/// `GET /gateway/projects/:id/cortex/proposals`
pub async fn handle_list_proposals(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    Ok(Json(json!({ "proposals": blocking(move || Ok(cortex::list_proposals(&root))).await? })))
}

/// `POST /gateway/projects/:id/cortex/proposals/:pid/approve` — optional body edits the entry first.
pub async fn handle_approve_proposal(
    State(engine): State<GatewayEngine>,
    Path((id, pid)): Path<(String, String)>,
    body: Option<Json<KnowledgeInput>>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let edited = body.map(|Json(b)| b);
    let entry = blocking(move || cortex::approve_proposal(&root, &pid, edited.as_ref())).await?;
    emit(&engine, &id, "cortex_knowledge_approved", format!("Knowledge approved: {}", entry.title), Some(&entry.id));
    Ok(Json(json!(entry)))
}

/// `POST /gateway/projects/:id/cortex/proposals/:pid/reject`
pub async fn handle_reject_proposal(
    State(engine): State<GatewayEngine>,
    Path((id, pid)): Path<(String, String)>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let target = pid.clone();
    blocking(move || cortex::reject_proposal(&root, &target)).await?;
    emit(&engine, &id, "cortex_knowledge_rejected", format!("Proposal rejected: {pid}"), Some(&pid));
    Ok(Json(json!({ "rejected": pid })))
}

/// `GET /gateway/projects/:id/cortex/summaries/estimate`
pub async fn handle_summaries_estimate(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let est = blocking(move || {
        cortex::refresh_map(&root)?;
        Ok(cortex::estimate_summaries(&root))
    })
    .await?;
    Ok(Json(json!(est)))
}

#[derive(Deserialize, Default)]
pub struct GenerateQuery {
    /// Max files to summarize in this call (default 25, max 200).
    max_files: Option<usize>,
}

/// `POST /gateway/projects/:id/cortex/summaries/generate` — summarizes pending files until the
/// batch limit or the daily cap. Requires `summaries_enabled`.
pub async fn handle_summaries_generate(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<GenerateQuery>,
) -> Result<Json<Value>, GatewayError> {
    let root = root_of(&engine, &id)?;
    let settings = cortex::load_settings(&root);
    if !settings.summaries_enabled {
        return Err(GatewayError::BadRequest("Summaries are not enabled for this project".into()));
    }
    let r = root.clone();
    let (map, pending) = blocking(move || {
        let (map, _) = cortex::refresh_map(&r)?;
        let pending = cortex::pending_files(&r, &map);
        Ok((map, pending))
    })
    .await?;
    let limit = q.max_files.unwrap_or(25).clamp(1, 200);
    let (mut done, mut failed, mut capped) = (0usize, 0usize, false);
    for rel in pending.iter().take(limit) {
        let Some(entry) = map.files.get(rel) else { continue };
        let Ok(source) = std::fs::read_to_string(root.join(rel)) else { continue };
        let cost = cortex::request_cost(&source);
        if cortex::used_today(&root) + cost > settings.summaries_daily_token_cap {
            capped = true;
            break;
        }
        let body = json!({
            "model": settings.summaries_model,
            "stream": false,
            "max_tokens": 200,
            "messages": [{ "role": "user", "content": cortex::summary_prompt(rel, &source) }],
        });
        // No project tag: summaries must not be indexed by the very Cortex they build (and stay out
        // of the on/off comparison), but they are still logged with source "cortex".
        let opts = ChatOptions { source: Some("cortex".into()), cortex_off: true, ..Default::default() };
        let text = match engine.chat_completions_with_options(None, body, opts).await {
            Ok(ChatReply::Json(v)) => {
                let used = v["usage"]["total_tokens"].as_u64().unwrap_or(cost);
                cortex::add_usage(&root, used);
                v["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().to_string()
            }
            _ => String::new(),
        };
        if text.is_empty() {
            failed += 1;
            continue;
        }
        let model = settings.summaries_model.clone();
        let (r, p, h) = (root.clone(), rel.clone(), entry.hash.clone());
        match blocking(move || cortex::write_summary(&r, &p, &h, &model, &text)).await {
            Ok(()) => done += 1,
            Err(_) => failed += 1,
        }
    }
    let remaining = pending.len().saturating_sub(done);
    emit(&engine, &id, "cortex_summaries", format!("Summarized {done} files ({remaining} pending)"), None);
    Ok(Json(
        json!({ "summarized": done, "failed": failed, "remaining": remaining, "capped": capped, "used_today": cortex::used_today(&root) }),
    ))
}
