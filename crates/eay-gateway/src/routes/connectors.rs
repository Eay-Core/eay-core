use crate::error::GatewayError;
use axum::{
    extract::{Path, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct SaveMcpPayload {
    name: Option<String>,
    #[serde(default = "default_stdio")]
    transport: String,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: std::collections::HashMap<String, String>,
    url: Option<String>,
    #[serde(default)]
    headers: std::collections::HashMap<String, String>,
    #[serde(default)]
    account_label: Option<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_stdio() -> String {
    "stdio".into()
}

fn summarize_builtin_tools(
    server: &str,
    label: &str,
    description: &str,
    status: &str,
    intent_gated: bool,
    (schemas, _index): (Vec<Value>, eay_gateway_core::mcp::McpToolIndex),
) -> Value {
    let prefix = format!("mcp__{server}__");
    let tools: Vec<Value> = schemas
        .iter()
        .filter_map(|t| {
            let func = t.get("function")?;
            let raw_name = func.get("name")?.as_str()?;
            let name = raw_name.strip_prefix(&prefix).unwrap_or(raw_name);
            let desc = func.get("description").and_then(Value::as_str).unwrap_or("").trim();
            Some(json!({ "name": name, "description": desc }))
        })
        .collect();
    json!({
        "name": server,
        "label": label,
        "description": description,
        "status": status,
        "intent_gated": intent_gated,
        "tools": tools,
    })
}

pub async fn handle_list_mcp(State(engine): State<GatewayEngine>) -> Json<Value> {
    let github_status = if eay_gateway_core::github::is_connected(&engine.store) { "active" } else { "requires_auth" };
    let builtin_servers = vec![
        summarize_builtin_tools(
            eay_gateway_core::media_tools::MEDIA_SERVER,
            "Media & Documents",
            "Generate images, TTS audio, and downloadable PDF/DOCX/HTML/CSV/MD files.",
            "active",
            true,
            eay_gateway_core::media_tools::tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::workspace::SERVER,
            "Workspace Files & Terminal",
            "Read, edit, search files, and run commands inside the active project folder.",
            "active",
            false,
            eay_gateway_core::workspace::tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::cortex::CORTEX_SERVER,
            "Project Cortex",
            "Symbol-aware codebase search, outline, call graph, and project knowledge.",
            "active",
            false,
            eay_gateway_core::cortex::tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::search::WEB_SERVER,
            "Web Search & Fetch",
            "Search the web and read live documentation pages.",
            "active",
            false,
            eay_gateway_core::search::tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::github::GITHUB_SERVER,
            "GitHub",
            "Inspect pull requests, issues, workflows, and create PRs.",
            github_status,
            true,
            eay_gateway_core::github::tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::telegram_account::SERVER,
            "Telegram Account",
            "List your chats, leave groups and channels, delete chats and manage folders. Every change asks you first.",
            if eay_gateway_core::telegram_account::is_connected(&engine.store) { "active" } else { "requires_auth" },
            true,
            eay_gateway_core::telegram_account::tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::store::TASKS_SERVER,
            "Project Tasks",
            "Create, update, and track project Kanban tasks and blockers.",
            "active",
            true,
            eay_gateway_core::store::task_tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::skills::SERVER,
            "Skills",
            "Search, read, create, install, and update skills.",
            "active",
            true,
            eay_gateway_core::skills::tools(),
        ),
        summarize_builtin_tools(
            eay_gateway_core::control::SERVER,
            "Gateway Control",
            "Inspect gateway health, providers, and routing status via Assistant.",
            "active",
            false,
            eay_gateway_core::control::tools(),
        ),
    ];
    Json(json!({
        "mcp_servers": engine.store.list_mcp_servers(),
        "builtin_servers": builtin_servers,
    }))
}

pub async fn handle_save_mcp(State(engine): State<GatewayEngine>, Json(p): Json<SaveMcpPayload>) -> Result<Json<Value>, GatewayError> {
    let name = p.name.as_deref().unwrap_or("");
    let prev_label = engine.store.get_mcp_server(name).and_then(|s| s.account_label);
    let mut rec = engine
        .store
        .save_mcp_server(name, &p.transport, p.command.as_deref(), &p.args, &p.env, p.url.as_deref(), &p.headers, p.enabled)
        .map_err(GatewayError::BadRequest)?;
    let final_label = p.account_label.or(prev_label);
    engine.store.set_mcp_account_label(&rec.name, final_label.as_deref());
    rec.account_label = final_label.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Ok(Json(json!({ "mcp_server": rec })))
}

pub async fn handle_toggle_mcp(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Result<Json<Value>, GatewayError> {
    let rec = engine.store.toggle_mcp_server(&name).map_err(GatewayError::NotFound)?;
    eay_gateway_core::mcp::shutdown_server(&name);
    Ok(Json(json!({ "mcp_server": rec })))
}

pub async fn handle_delete_mcp(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Json<Value> {
    let deleted = engine.store.delete_mcp_server(&name).unwrap_or(false);
    eay_gateway_core::mcp::shutdown_server(&name);
    Json(json!({ "status": if deleted { "deleted" } else { "not_found" } }))
}

/// Bulk-adds servers from a pasted Claude Desktop / Cursor / Claude Code / VS Code MCP config.
pub async fn handle_import_mcp(State(engine): State<GatewayEngine>, Json(cfg): Json<Value>) -> Result<Json<Value>, GatewayError> {
    let parsed = eay_gateway_core::mcp::parse_client_config(&cfg);
    if parsed.is_empty() {
        return Err(GatewayError::BadRequest("No MCP servers found; paste a JSON object with an \"mcpServers\" map".into()));
    }
    let (mut imported, mut errors) = (Vec::new(), Vec::new());
    for m in parsed {
        match engine.store.save_mcp_server(&m.name, &m.transport, m.command.as_deref(), &m.args, &m.env, m.url.as_deref(), &m.headers, true)
        {
            Ok(rec) => imported.push(rec.name),
            Err(e) => errors.push(json!({ "name": m.name, "error": e })),
        }
    }
    Ok(Json(json!({ "imported": imported, "errors": errors })))
}

#[derive(Deserialize)]
pub struct CallMcpPayload {
    tool: String,
    #[serde(default)]
    arguments: Value,
}

/// Runs one tool directly, so a connector can be tried without a model in the loop.
pub async fn handle_mcp_call(
    State(engine): State<GatewayEngine>,
    Path(name): Path<String>,
    Json(p): Json<CallMcpPayload>,
) -> Result<Json<Value>, GatewayError> {
    let srv = engine.store.get_mcp_server(&name).ok_or_else(|| GatewayError::NotFound("MCP server not found".into()))?;
    let args = if p.arguments.is_null() { json!({}) } else { p.arguments };
    let t = std::time::Instant::now();
    let res = eay_gateway_core::mcp::call_tool(&engine.http_client, &srv, &p.tool, args).await;
    let ms = t.elapsed().as_millis() as u64;
    Ok(Json(match res {
        Ok(out) => json!({ "ok": true, "output": out, "duration_ms": ms }),
        Err(e) => json!({ "ok": false, "output": e, "duration_ms": ms }),
    }))
}

pub async fn handle_mcp_tools(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Result<Json<Value>, GatewayError> {
    let srv = engine.store.get_mcp_server(&name).ok_or_else(|| GatewayError::NotFound("MCP server not found".into()))?;
    let tools = eay_gateway_core::mcp::list_tools_openai(&engine.http_client, &srv).await.map_err(GatewayError::BadGateway)?;
    Ok(Json(json!({ "tools": tools })))
}

#[derive(Deserialize)]
pub struct StartMcpOAuthPayload {
    name: String,
    url: String,
}

/// Starts a generic MCP OAuth 2.0 browser sign-in flow (RFC 9728 / 8414 / 7591 + PKCE).
pub async fn handle_mcp_oauth_start(
    State(engine): State<GatewayEngine>,
    Json(p): Json<StartMcpOAuthPayload>,
) -> Result<Json<Value>, GatewayError> {
    let res = eay_gateway_core::mcp_oauth::start_mcp_oauth(&engine.http_client, &engine.store, &p.name, &p.url)
        .await
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(res))
}

fn default_true() -> bool {
    true
}
