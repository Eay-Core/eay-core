use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct SaveAgentPayload {
    name: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default = "default_auto")]
    model: String,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    personality: String,
    temperature: Option<f64>,
    max_tokens: Option<u64>,
    /// `{"mode":"read_only","allow":["fs/*"],"deny":["write_file"]}` for gateway-run MCP tools.
    #[serde(default)]
    tool_policy: eay_gateway_core::mcp::ToolPolicy,
    /// MCP servers this agent uses on a loopback request (or a subagent of one). Example: `["filesystem"]`.
    #[serde(default)]
    mcp: Vec<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_auto() -> String {
    "auto".into()
}

pub async fn handle_list_agents(State(engine): State<GatewayEngine>) -> Json<Value> {
    Json(json!({ "agents": engine.store.list_agents() }))
}

pub async fn handle_save_agent(State(engine): State<GatewayEngine>, Json(p): Json<SaveAgentPayload>) -> Result<Json<Value>, GatewayError> {
    let name = p.name.as_deref().unwrap_or("");
    let agent = engine
        .store
        .save_agent(
            name,
            &p.description,
            &p.model,
            &p.skills,
            &p.personality,
            p.temperature,
            p.max_tokens,
            &p.tool_policy,
            p.enabled,
            &p.mcp,
        )
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "agent": agent })))
}

pub async fn handle_put_agent(
    State(engine): State<GatewayEngine>,
    Path(name): Path<String>,
    Json(p): Json<SaveAgentPayload>,
) -> Result<Json<Value>, GatewayError> {
    let agent = engine
        .store
        .save_agent(
            &name,
            &p.description,
            &p.model,
            &p.skills,
            &p.personality,
            p.temperature,
            p.max_tokens,
            &p.tool_policy,
            p.enabled,
            &p.mcp,
        )
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "agent": agent })))
}

pub async fn handle_delete_agent(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Result<Json<Value>, GatewayError> {
    let deleted = engine.store.delete_agent(&name).map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "status": if deleted { "deleted" } else { "not_found" } })))
}

pub async fn handle_toggle_agent(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Result<Json<Value>, GatewayError> {
    let agent = engine.store.toggle_agent(&name).map_err(|e| {
        if e == "Agent not found" {
            GatewayError::NotFound(e)
        } else {
            GatewayError::BadRequest(e)
        }
    })?;
    Ok(Json(json!({ "agent": agent })))
}

#[derive(Deserialize)]
pub struct SaveTeamPayload {
    /// Set to update this team. Omit to create a new id.
    id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    lead: String,
    #[serde(default)]
    members: Vec<String>,
}

pub async fn handle_list_teams(State(engine): State<GatewayEngine>) -> Json<Value> {
    Json(json!({ "teams": engine.store.list_teams() }))
}

pub async fn handle_save_team(State(engine): State<GatewayEngine>, Json(p): Json<SaveTeamPayload>) -> Result<Json<Value>, GatewayError> {
    let team =
        engine.store.save_team(p.id.as_deref(), p.name.as_deref().unwrap_or(""), &p.lead, &p.members).map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "team": team })))
}

pub async fn handle_delete_team(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Json<Value> {
    let deleted = engine.store.delete_team(&id).unwrap_or(false);
    Json(json!({ "status": if deleted { "deleted" } else { "not_found" } }))
}

#[derive(Deserialize)]
pub struct ListQuery {
    limit: Option<usize>,
}

/// Sessions with their message counts, newest first.
pub async fn handle_list_sessions(State(engine): State<GatewayEngine>, Query(q): Query<ListQuery>) -> Json<Value> {
    Json(json!({ "sessions": engine.store.list_sessions(q.limit.unwrap_or(100).min(1000)) }))
}

/// One session: its messages and the subagents that ran in it. `id` is the full storage id from
/// the list (`key:<key-id>:<session>` or `local:<session>`); a bare id means the local session.
pub async fn handle_get_session(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Result<Json<Value>, GatewayError> {
    let storage = if engine.store.session_updated_at(&id).is_some() { id } else { eay_gateway_core::engine::session_storage_id(None, &id) };
    let updated_at = engine.store.session_updated_at(&storage).ok_or_else(|| GatewayError::NotFound("Session not found".into()))?;
    let name = storage.rsplit(':').next().unwrap_or(&storage).to_string();
    let subagents: Vec<Value> = engine
        .activity
        .list_runs()
        .into_iter()
        .filter(|r| r.parent_session.as_deref() == Some(name.as_str()))
        .filter_map(|r| serde_json::to_value(r).ok())
        .collect();
    Ok(Json(json!({
        "id": storage, "session": name, "updated_at": updated_at,
        "team": engine.store.session_team(&storage),
        "title": engine.store.session_title(&storage),
        "messages": engine.store.get_session_messages(&storage),
        "subagents": subagents,
    })))
}

#[derive(Deserialize)]
pub struct RenameSessionPayload {
    title: String,
}

/// `PATCH /gateway/sessions/:id` `{"title":"…"}` renames a session (an empty title clears it).
pub async fn handle_rename_session(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Json(p): Json<RenameSessionPayload>,
) -> Result<Json<Value>, GatewayError> {
    let storage = if engine.store.session_updated_at(&id).is_some() { id } else { eay_gateway_core::engine::session_storage_id(None, &id) };
    if !engine.store.set_session_title(&storage, &p.title).map_err(GatewayError::BadRequest)? {
        return Err(GatewayError::NotFound("Session not found".into()));
    }
    Ok(Json(json!({ "id": storage, "title": engine.store.session_title(&storage) })))
}

pub async fn handle_delete_session(State(engine): State<GatewayEngine>, Path(id): Path<String>) -> Json<Value> {
    // Admin can pass a full storage id (`key:<id>:<sid>`) or a bare id for local (no-key) sessions.
    let raw = engine.store.delete_session(&id).unwrap_or(false);
    let local = engine.store.delete_session(&eay_gateway_core::engine::session_storage_id(None, &id)).unwrap_or(false);
    let deleted = raw || local;
    Json(json!({ "status": if deleted { "deleted" } else { "not_found" } }))
}

fn default_true() -> bool {
    true
}

/// The workspace assistant's settings: access mode, approval and model (agent model id or combo).
pub async fn handle_get_assistant(State(engine): State<GatewayEngine>) -> Json<Value> {
    Json(assistant_json(&engine))
}

fn assistant_json(engine: &GatewayEngine) -> Value {
    use eay_gateway_core::control;
    let (mode, approval) = control::assistant_access(&engine.store);
    let model = engine.store.get_agent(control::ASSISTANT_AGENT).map(|a| a.model).unwrap_or_else(|| "auto".into());
    json!({ "agent": control::ASSISTANT_AGENT, "mode": mode, "approval": approval, "model": model,
            "modes": control::MODES, "approvals": control::APPROVALS })
}

#[derive(Deserialize)]
pub struct AssistantPayload {
    mode: Option<String>,
    approval: Option<String>,
    model: Option<String>,
}

pub async fn handle_put_assistant(
    State(engine): State<GatewayEngine>,
    Json(p): Json<AssistantPayload>,
) -> Result<Json<Value>, GatewayError> {
    use eay_gateway_core::control;
    control::set_assistant_access(&engine.store, p.mode.as_deref(), p.approval.as_deref()).map_err(GatewayError::BadRequest)?;
    if let Some(model) = p.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        control::seed_assistant(&engine.store).map_err(GatewayError::Internal)?;
        let a = engine.store.get_agent(control::ASSISTANT_AGENT).ok_or_else(|| GatewayError::Internal("assistant missing".into()))?;
        engine
            .store
            .save_agent(
                &a.name,
                &a.description,
                model,
                &a.skills,
                &a.personality,
                a.temperature,
                a.max_tokens,
                &a.tool_policy,
                true,
                &a.mcp,
            )
            .map_err(GatewayError::BadRequest)?;
    }
    Ok(Json(assistant_json(&engine)))
}
