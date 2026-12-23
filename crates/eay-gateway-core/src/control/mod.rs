//! Built-in `eay_control` tools: what the Workspace Assistant (`eay-assistant`) uses to read and
//! run the whole gateway and workspace. Offered only to runs of that agent. Outputs never carry
//! secrets (API keys, OAuth credentials, virtual key values, MCP env/headers).

mod change;
mod god;

use crate::engine::GatewayEngine;
use crate::mcp::McpToolIndex;
use crate::providers::{OAUTH_PROVIDERS, PROVIDERS};
use serde_json::{json, Value};

pub const SERVER: &str = "eay_control";
/// The reserved agent the workspace's assistant panel runs as.
pub const ASSISTANT_AGENT: &str = "eay-assistant";
/// Seeded as the assistant's personality: what EAY is and how to work.
pub const KNOWLEDGE: &str = include_str!("knowledge.md");

const MAX_SESSIONS: i64 = 500;
/// Top-level pages of eay-workspace (its router paths).
const PAGES: [&str; 9] = ["workspace", "projects", "tasks", "agents", "activity", "skills", "mcp", "github", "gateway"];

/// What a tool needs before the assistant may use it; modes unlock tiers in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Read,
    /// Changes only what the user sees (theme, page); never server data.
    Ui,
    Change,
    /// Create and delete.
    God,
}

pub const MODES: [&str; 3] = ["read_only", "standard", "god"];
pub const APPROVALS: [&str; 3] = ["auto", "manual_for_writes", "manual"];

fn mode_tier(mode: &str) -> Tier {
    match mode {
        "god" => Tier::God,
        "read_only" => Tier::Ui,
        _ => Tier::Change,
    }
}

/// The assistant's `(mode, approval)`, from settings, defaulting to `standard` + `manual_for_writes`.
pub fn assistant_access(store: &crate::store::GatewayStore) -> (String, String) {
    let pick = |key: &str, allowed: &[&str], default: &str| {
        store.get_setting(key).filter(|v| allowed.contains(&v.as_str())).unwrap_or_else(|| default.to_string())
    };
    (pick("assistant_mode", &MODES, "standard"), pick("assistant_approval", &APPROVALS, "manual_for_writes"))
}

pub fn set_assistant_access(store: &crate::store::GatewayStore, mode: Option<&str>, approval: Option<&str>) -> Result<(), String> {
    if let Some(m) = mode {
        if !MODES.contains(&m) {
            return Err(format!("unknown assistant mode '{m}'; use read_only, standard or god"));
        }
        store.set_setting("assistant_mode", m)?;
    }
    if let Some(a) = approval {
        if !APPROVALS.contains(&a) {
            return Err(format!("unknown approval '{a}'; use auto, manual_for_writes or manual"));
        }
        store.set_setting("assistant_approval", a)?;
    }
    Ok(())
}

/// The policy every `eay-assistant` run uses, built from settings at run time so editing the agent
/// record can never widen it: tools above the mode's tier are denied by name.
pub fn assistant_policy(store: &crate::store::GatewayStore) -> crate::mcp::ToolPolicy {
    let (mode, approval) = assistant_access(store);
    let max = mode_tier(&mode);
    let mut deny: Vec<String> = specs().into_iter().filter(|s| s.2 > max).map(|s| format!("{SERVER}/{}", s.0)).collect();
    if max < Tier::Change {
        deny.extend(crate::skills::WRITE_TOOLS.map(|t| format!("{}/{t}", crate::skills::SERVER)));
    }
    crate::mcp::ToolPolicy { approval: Some(approval), deny, ..Default::default() }
}

/// Refuses any change aimed at the assistant itself, in every mode; only a person may do that.
pub fn guard_self(target: &str) -> Result<(), String> {
    if target.trim() == ASSISTANT_AGENT {
        return Err("The assistant cannot change its own configuration. Ask the user to use the Assistant settings page.".into());
    }
    Ok(())
}

/// Creates `eay-assistant` on first boot; an existing one (with the user's model choice) is kept.
pub fn seed_assistant(store: &crate::store::GatewayStore) -> Result<(), String> {
    if store.get_agent(ASSISTANT_AGENT).is_some() {
        return Ok(());
    }
    // Its real policy comes from `assistant_policy` at run time; the stored one is unused.
    store
        .save_agent(ASSISTANT_AGENT, "EAY Workspace Assistant", "auto", &[], KNOWLEDGE, None, None, &Default::default(), true, &[])
        .map(|_| ())
}

/// `(name, description, tier, parameters)` for every tool.
fn specs() -> Vec<(&'static str, &'static str, Tier, Value)> {
    let none = json!({ "type": "object", "properties": {} });
    let query = |d: &str| json!({ "type": "object", "properties": { "query": { "type": "string", "description": d } } });
    vec![
        ("overview", "Snapshot of the whole setup: request/token totals, connected providers, routing strategy and counts of agents, combos, skills, MCP servers, projects and sessions.", Tier::Read, none.clone()),
        ("list_providers", "Connected providers and their status (enabled, has key, last error, latency) plus the order `auto` tries them. Never returns keys or tokens.", Tier::Read, none.clone()),
        ("list_models", "Model ids usable right now: auto modes, combos, then each connected provider's models.", Tier::Read,
            json!({ "type": "object", "properties": { "provider": { "type": "string", "description": "Only this provider id (for example `claude`, `openai`)." } } })),
        ("list_combos", "Saved combos and the models each one tries, in order.", Tier::Read, none.clone()),
        ("list_agents", "Saved agents: name, description, model, personality, skills, MCP servers, enabled.", Tier::Read, none.clone()),
        ("list_teams", "Saved multi-agent teams: id, name, lead, members, project.", Tier::Read, none.clone()),
        ("list_skills", "Installed skills: name, description, enabled, source.", Tier::Read, none.clone()),
        ("list_mcp_servers", "External MCP servers: name, transport, enabled.", Tier::Read, none),
        ("get_usage", "Usage totals plus the most recent requests (provider, model, tokens, status).", Tier::Read,
            json!({ "type": "object", "properties": { "recent": { "type": "integer", "description": "How many recent requests (0-50, default 10)." } } })),
        ("list_projects", "Projects (id, name, folder). Pass `query` to find one by name; every word must match.", Tier::Read, query("Part of the project name.")),
        ("get_prefs", "Workspace prefs. Without `key`: the keys and their sizes. With `key`: that value.", Tier::Read,
            json!({ "type": "object", "properties": { "key": { "type": "string" } } })),
        ("list_sessions", "Chat sessions, newest first: id, title, project, message count, updated time. Metadata only, never message content.", Tier::Read,
            json!({ "type": "object", "properties": {
                "project": { "type": "string", "description": "Project id or name to filter by." },
                "limit": { "type": "integer", "description": "1-100, default 30." } } })),
        ("search_sessions", "Sessions whose title matches `query` (every word must match). Metadata only.", Tier::Read, query("Words from the session title.")),
        ("set_theme", "Switch the workspace theme. Use an id from the theme list in the UI context.", Tier::Ui,
            json!({ "type": "object", "properties": { "theme": { "type": "string" } }, "required": ["theme"] })),
        ("navigate", "Open a page of the workspace app.", Tier::Ui,
            json!({ "type": "object", "properties": {
                "page": { "type": "string", "enum": PAGES },
                "project_id": { "type": "string", "description": "For `projects` and `tasks`." },
                "tab": { "type": "string", "description": "Sub-tab of `projects` or `gateway`, if any." } }, "required": ["page"] })),
        ("open_project", "Find a project by name or id and open it in a new chat session.", Tier::Ui, query("Project name or id.")),
        ("open_session", "Open an existing chat session by id (find it with list_sessions or search_sessions).", Tier::Ui,
            json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] })),
    ]
    .into_iter()
    .chain(change::specs().into_iter().map(|(n, d, p)| (n, d, Tier::Change, p)))
    .chain(god::specs().into_iter().map(|(n, d, p)| (n, d, Tier::God, p)))
    .collect()
}

pub fn tools() -> (Vec<Value>, McpToolIndex) {
    let mut index = McpToolIndex::default();
    let defs = specs()
        .into_iter()
        .map(|(name, description, tier, parameters)| {
            json!({ "type": "function", "function": {
                "name": index.insert_with(SERVER, name, tier <= Tier::Ui), "description": description, "parameters": parameters } })
        })
        .collect();
    (defs, index)
}

/// Runs one tool. `run_id` tags the `ui_action` events UI tools send.
pub fn call_tool(engine: &GatewayEngine, run_id: &str, tool: &str, args: &Value) -> String {
    let out = match tool {
        "set_theme" | "navigate" | "open_project" | "open_session" => match ui_action(engine, tool, args) {
            Ok(ui) => {
                change::emit(engine, run_id, ui.clone());
                json!({ "ok": true, "sent": ui })
            }
            Err(e) => return e,
        },
        _ if change::specs().iter().any(|s| s.0 == tool) => match change::call(engine, run_id, tool, args) {
            Ok(v) => v,
            Err(e) => return e,
        },
        _ if god::specs().iter().any(|s| s.0 == tool) => match god::call(engine, run_id, tool, args) {
            Ok(v) => v,
            Err(e) => return e,
        },
        "overview" => overview(engine),
        "list_providers" => list_providers(engine),
        "list_models" => list_models(engine, args["provider"].as_str()),
        "list_combos" => json!({ "combos": engine.store.list_combos() }),
        "list_agents" => json!({ "agents": engine.store.list_agents().into_iter().map(|a| json!({
            "name": a.name, "description": a.description, "model": a.model, "personality": a.personality, "skills": a.skills, "mcp": a.mcp, "enabled": a.enabled,
        })).collect::<Vec<_>>() }),
        "list_teams" => json!({ "teams": engine.store.list_teams().into_iter().map(|t| json!({
            "id": t.id, "name": t.name, "lead": t.lead, "members": t.members, "project": t.project,
        })).collect::<Vec<_>>() }),
        "list_skills" => json!({ "skills": engine.store.list_skills().into_iter().map(|s| json!({
            "name": s.name, "description": s.description, "enabled": s.enabled, "source": s.source,
        })).collect::<Vec<_>>() }),
        "list_mcp_servers" => json!({ "servers": engine.store.list_mcp_servers().into_iter().map(|s| json!({
            "name": s.name, "transport": s.transport, "enabled": s.enabled, "account": s.account_label,
        })).collect::<Vec<_>>() }),
        "get_usage" => {
            let n = args["recent"].as_i64().unwrap_or(10).clamp(0, 50);
            json!({ "totals": engine.store.get_stats(), "recent": engine.store.list_usage(n) })
        }
        "list_projects" => list_projects(engine, args["query"].as_str()),
        "get_prefs" => get_prefs(engine, args["key"].as_str()),
        "list_sessions" => {
            let limit = args["limit"].as_u64().unwrap_or(30).clamp(1, 100) as usize;
            let project = args["project"].as_str().map(str::trim).filter(|p| !p.is_empty());
            let pid = project.map(|p| resolve_project_id(engine, p));
            json!({ "sessions": sessions(engine).into_iter().filter(|s| pid.as_ref().is_none_or(|id| s["project_id"] == json!(id))).take(limit).collect::<Vec<_>>() })
        }
        "search_sessions" => {
            let q = args["query"].as_str().unwrap_or("");
            json!({ "sessions": sessions(engine).into_iter().filter(|s| matches(s["title"].as_str().unwrap_or(""), q)).take(30).collect::<Vec<_>>() })
        }
        _ => return format!("Error: unknown eay_control tool `{tool}`"),
    };
    serde_json::to_string(&out).unwrap_or_default()
}

/// The `ui_action` payload for a UI tool, or a message for the model when the input is wrong.
fn ui_action(engine: &GatewayEngine, tool: &str, args: &Value) -> Result<Value, String> {
    let arg = |k: &str| args[k].as_str().map(str::trim).filter(|v| !v.is_empty());
    match tool {
        // The workspace owns the theme list (built-in + custom) and ignores ids it does not know.
        "set_theme" => Ok(json!({ "kind": "set_theme", "theme": arg("theme").ok_or("Error: `theme` is required")? })),
        "navigate" => {
            let page =
                arg("page").filter(|p| PAGES.contains(p)).ok_or_else(|| format!("Error: `page` must be one of {}", PAGES.join(", ")))?;
            Ok(json!({ "kind": "navigate", "page": page, "project_id": arg("project_id"), "tab": arg("tab") }))
        }
        "open_project" => {
            let q = arg("query").ok_or("Error: `query` is required")?;
            let all = engine.store.list_projects();
            let hits: Vec<_> = match all.iter().find(|p| p.id == q) {
                Some(p) => vec![p],
                None => all.iter().filter(|p| matches(&p.name, q)).collect(),
            };
            match hits.as_slice() {
                [p] => Ok(json!({ "kind": "open_project", "project_id": p.id, "name": p.name, "new_session": true })),
                [] => Err(format!("No project matches `{q}`. Use list_projects to see them all.")),
                many => Err(format!(
                    "Several projects match `{q}`; ask the user which one: {}",
                    serde_json::to_string(&many.iter().map(|p| json!({ "id": p.id, "name": p.name })).collect::<Vec<_>>())
                        .unwrap_or_default()
                )),
            }
        }
        _ => {
            let id = arg("id").ok_or("Error: `id` is required")?;
            match engine.store.get_workspace_session(id) {
                Some(s) => Ok(json!({ "kind": "open_session", "session_id": id, "project_id": s["projectId"] })),
                None => Err(format!("No session with id `{id}`.")),
            }
        }
    }
}

/// Every whitespace-separated word of `query` appears in `text`, case-insensitive.
/// shortcut: substring match, no typo tolerance; upgrade to a scored fuzzy match if names get long.
pub(crate) fn matches(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query.to_lowercase().split_whitespace().all(|w| text.contains(w))
}

fn overview(engine: &GatewayEngine) -> Value {
    let s = &engine.store;
    let settings = s.get_gateway_settings();
    json!({
        "stats": s.get_stats(),
        "routing_strategy": settings.routing_strategy,
        "auto_order": engine.auto_provider_order(&settings),
        "agents": s.list_agents().len(),
        "teams": s.list_teams().len(),
        "combos": s.list_combos().len(),
        "skills": s.list_skills().iter().filter(|k| k.enabled).count(),
        "mcp_servers": s.list_mcp_servers().len(),
        "projects": s.list_projects().len(),
        "sessions": sessions(engine).len(),
    })
}

fn list_providers(engine: &GatewayEngine) -> Value {
    let s = &engine.store;
    let accounts = s.list_accounts();
    let subscriptions: Vec<Value> = OAUTH_PROVIDERS
        .iter()
        .filter_map(|o| {
            let accs: Vec<Value> = accounts
                .iter()
                .filter(|a| a.provider == o.id)
                .map(|a| json!({ "label": a.label, "enabled": a.enabled, "last_error": a.last_error }))
                .collect();
            (!accs.is_empty()).then(|| json!({ "id": o.id, "name": o.name, "enabled": s.is_provider_enabled(o.id), "accounts": accs }))
        })
        .collect();
    let api_keys: Vec<Value> = s
        .list_providers()
        .into_iter()
        .map(|r| {
            let name = PROVIDERS.iter().find(|p| p.id == r.id).map(|p| p.name).unwrap_or(&r.id);
            json!({ "id": r.id, "name": name, "enabled": r.enabled, "has_key": r.has_key, "default_model": r.default_model,
                    "error": r.error, "latency_ms": r.latency_ms, "verified_at": r.verified_at })
        })
        .collect();
    json!({ "auto_order": engine.auto_provider_order(&s.get_gateway_settings()), "subscriptions": subscriptions, "api_key_providers": api_keys })
}

fn list_models(engine: &GatewayEngine, only: Option<&str>) -> Value {
    let settings = engine.store.get_gateway_settings();
    let mut providers = Vec::new();
    for id in engine.auto_provider_order(&settings).into_iter().filter(|id| only.is_none_or(|o| o == id)) {
        let (alias, seeds) = match (OAUTH_PROVIDERS.iter().find(|o| o.id == id), PROVIDERS.iter().find(|p| p.id == id)) {
            (Some(o), _) => (o.alias, o.seed_models),
            (None, Some(p)) => (p.alias, p.callable_seeds()),
            _ => continue,
        };
        let models: Vec<String> = engine.store.display_models(&id, seeds).into_iter().map(|m| format!("{alias}/{m}")).collect();
        providers.push(json!({ "provider": id, "models": models }));
    }
    json!({ "auto": engine.auto_model_ids(), "providers": providers })
}

fn list_projects(engine: &GatewayEngine, query: Option<&str>) -> Value {
    let q = query.unwrap_or("");
    let projects: Vec<Value> = engine
        .store
        .list_projects()
        .into_iter()
        .filter(|p| matches(&p.name, q))
        .map(|p| {
            let missing = p.root.as_deref().is_some_and(|r| !std::path::Path::new(r).is_dir());
            json!({ "id": p.id, "name": p.name, "root": p.root, "folder_missing": missing, "updated_at": p.updated_at })
        })
        .collect();
    json!({ "projects": projects })
}

/// A project id as given, or the id of the one project whose name matches.
fn resolve_project_id(engine: &GatewayEngine, project: &str) -> String {
    let all = engine.store.list_projects();
    if all.iter().any(|p| p.id == project) {
        return project.to_string();
    }
    let hits: Vec<_> = all.iter().filter(|p| matches(&p.name, project)).collect();
    match hits.as_slice() {
        [one] => one.id.clone(),
        _ => project.to_string(),
    }
}

fn get_prefs(engine: &GatewayEngine, key: Option<&str>) -> Value {
    let prefs = engine.store.workspace_prefs();
    match key {
        Some(k) => json!({ "key": k, "value": prefs.get(k) }),
        None => json!({ "keys": prefs.iter().map(|(k, v)| json!({ "key": k, "bytes": v.to_string().len() })).collect::<Vec<_>>() }),
    }
}

/// Workspace sessions as metadata, newest first, without the assistant's own threads.
fn sessions(engine: &GatewayEngine) -> Vec<Value> {
    engine
        .store
        .list_workspace_sessions(MAX_SESSIONS)
        .into_iter()
        .filter(|s| s["kind"] != "assistant")
        .map(|s| {
            json!({
                "id": s["id"], "title": s["title"], "project_id": s["projectId"],
                "messages": s["messages"].as_array().map_or(0, Vec::len), "updated_at": s["updatedAt"],
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
