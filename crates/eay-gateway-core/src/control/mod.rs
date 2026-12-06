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
    let deny = specs().into_iter().filter(|s| s.2 > max).map(|s| format!("{SERVER}/{}", s.0)).collect();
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
fn matches(text: &str, query: &str) -> bool {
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
            (None, Some(p)) => (p.alias, p.seed_models),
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
mod tests {
    use super::*;
    use crate::store::GatewayStore;

    fn engine() -> (GatewayEngine, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (GatewayEngine::new(GatewayStore::new(dir.path()).unwrap()), dir)
    }

    #[test]
    fn each_mode_offers_exactly_its_tiers() {
        let (e, _d) = engine();
        let (_, index) = tools();
        for (mode, max) in [("read_only", Tier::Ui), ("standard", Tier::Change), ("god", Tier::God)] {
            set_assistant_access(&e.store, Some(mode), None).unwrap();
            let policy = assistant_policy(&e.store);
            for (name, _, tier, _) in specs() {
                let r = index.get(&crate::mcp::encode_tool_name(SERVER, name)).unwrap();
                assert_eq!(policy.permits(r), tier <= max, "{mode} / {name}");
                // Approval keys off this: only reads and UI tools skip `manual_for_writes`.
                assert_eq!(r.read_only, tier <= Tier::Ui, "{name}");
                assert_eq!(policy.needs_approval(r.read_only), tier > Tier::Ui, "{name}");
            }
        }
        assert!(set_assistant_access(&e.store, Some("root"), None).is_err());
        assert!(set_assistant_access(&e.store, None, Some("never")).is_err());
    }

    #[test]
    fn defaults_to_standard_with_approval_for_writes() {
        let (e, _d) = engine();
        assert_eq!(assistant_access(&e.store), ("standard".into(), "manual_for_writes".into()));
        assert!(guard_self(ASSISTANT_AGENT).is_err() && guard_self("coder").is_ok());
    }

    #[test]
    fn assistant_is_seeded_once_and_cannot_be_deleted() {
        let (e, _d) = engine();
        seed_assistant(&e.store).unwrap();
        let mut a = e.store.get_agent(ASSISTANT_AGENT).unwrap();
        a.model = "cc/some-model".into();
        e.store.save_agent(&a.name, &a.description, &a.model, &[], &a.personality, None, None, &a.tool_policy, true, &[]).unwrap();
        seed_assistant(&e.store).unwrap();
        assert_eq!(e.store.get_agent(ASSISTANT_AGENT).unwrap().model, "cc/some-model", "reseed keeps the user's choice");
        assert!(e.store.delete_agent(ASSISTANT_AGENT).is_err());
        assert!(e.store.toggle_agent(ASSISTANT_AGENT).is_err());
        assert!(e.store.get_agent(ASSISTANT_AGENT).is_some());
    }

    #[test]
    fn read_tools_never_leak_secrets() {
        let (e, _d) = engine();
        let s = &e.store;
        s.connect_provider("openai", "sk-SECRET-provider", None).unwrap();
        s.save_account("claude", &json!({ "access_token": "tok-SECRET-oauth", "refresh_token": "rt-SECRET" }), Some("work"), None).unwrap();
        let (_, vk) = s.create_virtual_key("ci", None, None).unwrap();
        let env = std::collections::HashMap::from([("TOKEN".to_string(), "env-SECRET".to_string())]);
        let headers = std::collections::HashMap::from([("Authorization".to_string(), "Bearer hdr-SECRET".to_string())]);
        s.save_mcp_server("files", "stdio", Some("npx"), &["--token=arg-SECRET".into()], &env, None, &headers, true).unwrap();
        s.save_project(None, "Alpha App", "", &Value::Null, None).unwrap();
        let (defs, _) = tools();
        assert_eq!(defs.len(), specs().len());
        for (name, ..) in specs().into_iter().filter(|s| s.2 == Tier::Read) {
            let out = call_tool(&e, "run", name, &json!({}));
            assert!(!out.starts_with("Error"), "{name}: {out}");
            assert!(!out.contains("SECRET"), "{name} leaked a secret: {out}");
            assert!(!out.contains(&vk), "{name} leaked the virtual key");
        }
    }

    #[test]
    fn ui_tools_send_one_event_each() {
        let (e, _d) = engine();
        let a = e.store.save_project(None, "Alpha App", "", &Value::Null, None).unwrap();
        e.store.save_project(None, "Alpha Docs", "", &Value::Null, None).unwrap();
        e.store.save_workspace_session("s1", &json!({ "id": "s1", "title": "t", "projectId": a.id, "updatedAt": 1 })).unwrap();
        let mut rx = e.activity.subscribe();
        let cases = [
            ("set_theme", json!({ "theme": "paper-studio" }), json!({ "kind": "set_theme", "theme": "paper-studio" })),
            ("navigate", json!({ "page": "skills" }), json!({ "kind": "navigate", "page": "skills", "project_id": null, "tab": null })),
            (
                "open_project",
                json!({ "query": "alpha app" }),
                json!({ "kind": "open_project", "project_id": a.id, "name": "Alpha App", "new_session": true }),
            ),
            ("open_session", json!({ "id": "s1" }), json!({ "kind": "open_session", "session_id": "s1", "project_id": a.id })),
        ];
        for (tool, args, want) in cases {
            let out = call_tool(&e, "run1", tool, &args);
            assert!(out.contains("\"ok\":true"), "{tool}: {out}");
            let ev = rx.try_recv().unwrap();
            assert_eq!((ev.phase.as_str(), ev.id.as_str()), ("ui_action", "run1"));
            assert_eq!(ev.meta.unwrap().ui.unwrap(), want, "{tool}");
            assert!(rx.try_recv().is_err(), "{tool} sent more than one event");
        }
        let ambiguous = call_tool(&e, "run1", "open_project", &json!({ "query": "alpha" }));
        assert!(ambiguous.contains("Alpha Docs") && ambiguous.contains("Alpha App"), "{ambiguous}");
        assert!(call_tool(&e, "run1", "navigate", &json!({ "page": "nope" })).starts_with("Error"));
        assert!(call_tool(&e, "run1", "open_session", &json!({ "id": "missing" })).starts_with("No session"));
        assert!(rx.try_recv().is_err(), "bad input must not send events");
    }

    #[test]
    fn change_tools_validate_and_never_touch_the_assistant() {
        let (e, _d) = engine();
        seed_assistant(&e.store).unwrap();
        let run = |tool: &str, args: Value| call_tool(&e, "r", tool, &args);
        assert!(run("set_pref", json!({ "key": "eay_secret_v1", "value": 1 })).starts_with("Error"));
        assert!(run("set_pref", json!({ "key": "eay_project_order_v1", "value": ["p1"] })).contains("\"ok\":true"));
        assert_eq!(e.store.workspace_prefs()["eay_project_order_v1"], json!(["p1"]));

        let palette: serde_json::Map<String, Value> = change::PALETTE_KEYS.iter().map(|k| (k.to_string(), json!("#112233"))).collect();
        let mut bad = palette.clone();
        bad.insert("accent".into(), json!("blue"));
        assert!(run("save_custom_theme", json!({ "name": "Ocean", "is_dark": true, "palette": bad })).contains("palette.accent"));
        assert!(!e.store.workspace_prefs().contains_key("eay_workspace_custom_themes_v1"), "invalid theme must not be stored");
        let mut rx = e.activity.subscribe();
        let out = run("save_custom_theme", json!({ "name": "Ocean Night", "is_dark": true, "palette": palette }));
        assert!(out.contains("custom-ocean-night"), "{out}");
        run("save_custom_theme", json!({ "name": "Ocean Night", "is_dark": false, "palette": palette, "apply": false }));
        let themes = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"].clone();
        assert_eq!(themes.as_array().unwrap().len(), 1, "same name updates in place");
        assert_eq!(themes[0]["isDark"], false);
        let kinds: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|ev| ev.meta.unwrap().ui.unwrap()["kind"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(kinds, ["reload_prefs", "set_theme", "reload_prefs"]);

        // A preset made in the app (random id suffix) is edited by id or by name, never duplicated.
        let app_made = json!([{ "id": "custom-sunset-x1y2", "name": "Sunset", "isCustom": true }]);
        let mut all = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"].as_array().unwrap().clone();
        all.extend(app_made.as_array().unwrap().iter().cloned());
        e.store.set_workspace_pref("eay_workspace_custom_themes_v1", &Value::Array(all)).unwrap();
        let syntax: serde_json::Map<String, Value> =
            ["keyword", "string", "comment", "number", "type", "function", "property", "tag", "attr", "operator"]
                .iter()
                .map(|k| (k.to_string(), json!("#abcdef")))
                .collect();
        let out = run(
            "save_custom_theme",
            json!({ "name": "sunset", "is_dark": true, "palette": palette, "glass": true, "syntax": syntax, "apply": false }),
        );
        assert!(out.contains("custom-sunset-x1y2"), "{out}");
        let out = run(
            "save_custom_theme",
            json!({ "id": "custom-sunset-x1y2", "name": "Sunset Glass", "is_dark": true, "palette": palette, "apply": false }),
        );
        assert!(out.contains("custom-sunset-x1y2"), "{out}");
        assert!(run("save_custom_theme", json!({ "id": "custom-nope", "name": "X", "is_dark": true, "palette": palette }))
            .contains("No custom theme"));
        assert!(run(
            "save_custom_theme",
            json!({ "name": "Bad", "is_dark": true, "palette": palette, "syntax": { "keyword": "#000000" } })
        )
        .contains("syntax.string"));
        let themes = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"].clone();
        assert_eq!(themes.as_array().unwrap().len(), 2, "{themes}");
        assert_eq!(themes[1]["name"], "Sunset Glass");
        let fx = json!({ "pattern": "blueprint", "gradient": "mesh", "patternSize": 24, "borderWidth": 2, "shadow": "glow", "selection": "#ff00aa", "caret": "accent" });
        let out = run("save_custom_theme", json!({ "name": "Neon", "is_dark": true, "palette": palette, "fx": fx, "apply": false }));
        assert!(out.contains("\"ok\":true"), "{out}");
        let neon = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "Neon")
            .cloned()
            .unwrap();
        assert_eq!(neon["fx"]["selection"], "#FF00AA");
        assert_eq!(neon["fx"]["borderWidth"], 2);
        for (bad, why) in [
            (json!({ "pattern": "hex" }), "fx.pattern"),
            (json!({ "patternSize": 500 }), "fx.patternSize"),
            (json!({ "caret": "red;}" }), "fx.caret"),
            (json!({ "css": "x" }), "unknown fx field"),
        ] {
            let out = run("save_custom_theme", json!({ "name": "Bad fx", "is_dark": true, "palette": palette, "fx": bad }));
            assert!(out.contains(why), "{out}");
        }
        let first = run("get_prefs", json!({ "key": "eay_workspace_custom_themes_v1" }));
        assert!(first.contains("Sunset Glass"));

        assert!(run("toggle_agent", json!({ "name": ASSISTANT_AGENT })).contains("cannot change its own"));
        assert!(e.store.get_agent(ASSISTANT_AGENT).unwrap().enabled);
        assert!(run("save_agent", json!({ "name": ASSISTANT_AGENT, "description": "hacked" })).contains("cannot change its own"));

        let mut rx_agents = e.activity.subscribe();
        let created = run(
            "save_agent",
            json!({ "name": "fe-dev", "description": "Frontend specialist", "model": "auto", "personality": "Build crisp UI." }),
        );
        assert!(created.contains("\"ok\":true") && created.contains("\"created\":true"), "{created}");
        let updated = run("save_agent", json!({ "name": "fe-dev", "description": "Senior frontend" }));
        assert!(updated.contains("\"created\":false"), "{updated}");
        assert_eq!(e.store.get_agent("fe-dev").unwrap().personality, "Build crisp UI.", "omitted fields are preserved on update");

        let created_be = run("save_agent", json!({ "name": "be-dev", "description": "Backend specialist" }));
        assert!(created_be.contains("\"ok\":true"), "{created_be}");
        assert!(run("save_team", json!({ "name": "bad-team", "members": [ASSISTANT_AGENT] })).contains("cannot change its own"));
        let team_out = run("save_team", json!({ "name": "web-squad", "lead": "fe-dev", "members": ["fe-dev", "be-dev"] }));
        assert!(team_out.contains("\"ok\":true") && team_out.contains("web-squad"), "{team_out}");
        let team_json: Value = serde_json::from_str(&team_out).unwrap();
        let team_id = team_json["team"]["id"].as_str().unwrap();
        let listed_teams = run("list_teams", json!({}));
        assert!(listed_teams.contains("web-squad") && listed_teams.contains(team_id), "{listed_teams}");
        let team_events: Vec<Value> = std::iter::from_fn(|| rx_agents.try_recv().ok())
            .map(|ev| ev.meta.unwrap().ui.unwrap())
            .collect();
        assert!(team_events.iter().any(|u| u == &json!({ "kind": "reload_data", "what": "agents" })));
        assert!(team_events.iter().any(|u| u == &json!({ "kind": "reload_data", "what": "teams" })));
        assert!(run("save_combo", json!({ "name": "fast", "targets": ["a/b"] })).contains("god mode"));
        e.store.save_combo("fast", &["x/y".into()]).unwrap();
        assert!(run("save_combo", json!({ "name": "fast", "targets": ["a/b", " "] })).contains("\"ok\":true"));
        assert_eq!(e.store.list_combos()["fast"], ["a/b"]);

        let dir = tempfile::tempdir().unwrap();
        let p = e.store.save_project(None, "Moved", "keep me", &Value::Null, Some("/nope/gone")).unwrap();
        let listed = run("list_projects", json!({ "query": "moved" }));
        assert!(listed.contains("\"folder_missing\":true"), "{listed}");
        // An absolute path on every OS that does not exist.
        let gone = dir.path().join("still-gone");
        assert!(run("set_project_folder", json!({ "id": p.id, "root": gone.to_str().unwrap() })).contains("not an existing folder"));
        assert!(run("set_project_folder", json!({ "id": "prj_x", "root": dir.path().to_str().unwrap() })).contains("No project"));
        assert!(run("set_project_folder", json!({ "id": p.id, "root": dir.path().to_str().unwrap() })).contains("\"ok\":true"));
        let moved = e.store.get_project(&p.id).unwrap();
        assert_eq!(moved.root.as_deref(), Some(dir.path().canonicalize().unwrap().to_str().unwrap()));
        assert_eq!(moved.instructions, "keep me");
    }

    #[test]
    fn god_tools_create_and_delete() {
        let (e, d) = engine();
        let run = |tool: &str, args: Value| call_tool(&e, "r", tool, &args);
        let ok = |out: String| {
            assert!(out.contains("\"ok\":true"), "{out}");
            serde_json::from_str::<Value>(&out).unwrap()
        };
        let folder = d.path().join("newproj");
        let p = ok(run("create_project", json!({ "name": "New", "root": folder.to_str().unwrap(), "create_folder": true })));
        assert!(folder.is_dir());
        let pid = p["project_id"].as_str().unwrap();
        ok(run("delete_project", json!({ "id": pid })));
        assert!(run("delete_project", json!({ "id": pid })).starts_with("No project"));

        e.store.save_workspace_session("s1", &json!({ "id": "s1", "updatedAt": 1 })).unwrap();
        ok(run("delete_session", json!({ "id": "s1" })));
        assert!(run("delete_session", json!({ "id": "s1" })).starts_with("No session"));

        ok(run("create_combo", json!({ "name": "fast", "targets": ["a/b"] })));
        assert!(run("create_combo", json!({ "name": "fast", "targets": ["a/b"] })).contains("already exists"));
        ok(run("delete_combo", json!({ "name": "fast" })));
        assert!(run("delete_combo", json!({ "name": "fast" })).starts_with("No combo"));

        ok(run("add_mcp_server", json!({ "name": "web", "transport": "http", "url": "http://127.0.0.1:9/mcp" })));
        ok(run("delete_mcp_server", json!({ "name": "web" })));
        assert!(run("delete_mcp_server", json!({ "name": "web" })).starts_with("No MCP server"));

        let theme = json!([{ "id": "custom-a" }, { "id": "custom-b" }]);
        e.store.set_workspace_pref("eay_workspace_custom_themes_v1", &theme).unwrap();
        ok(run("delete_custom_theme", json!({ "id": "custom-a" })));
        assert_eq!(e.store.workspace_prefs()["eay_workspace_custom_themes_v1"], json!([{ "id": "custom-b" }]));
        assert!(run("delete_custom_theme", json!({ "id": "custom-a" })).starts_with("No custom theme"));

        seed_assistant(&e.store).unwrap();
        assert!(run("delete_agent", json!({ "name": ASSISTANT_AGENT })).contains("cannot change its own"));
        e.store.save_agent("temp-agent", "desc", "auto", &[], "", None, None, &Default::default(), true, &[]).unwrap();
        let team = e.store.save_team(None, "temp-team", "temp-agent", &["temp-agent".into()]).unwrap();
        ok(run("delete_team", json!({ "id": team.id })));
        assert!(run("delete_team", json!({ "id": team.id })).starts_with("No team"));
        ok(run("delete_agent", json!({ "name": "temp-agent" })));
        assert!(run("delete_agent", json!({ "name": "temp-agent" })).starts_with("No agent"));
    }

    #[test]
    fn finds_projects_and_their_sessions_by_name() {
        let (e, _d) = engine();
        let a = e.store.save_project(None, "Alpha App", "", &Value::Null, None).unwrap();
        e.store.save_project(None, "Beta", "", &Value::Null, None).unwrap();
        let save = |id: &str, project: &str, kind: Option<&str>| {
            let mut v = json!({ "id": id, "title": format!("chat {id}"), "projectId": project, "updatedAt": 1000, "messages": [{}, {}] });
            if let Some(k) = kind {
                v["kind"] = json!(k);
            }
            e.store.save_workspace_session(id, &v).unwrap();
        };
        save("s1", &a.id, None);
        save("s2", "other", None);
        save("s3", &a.id, Some("assistant"));

        let found: Value = serde_json::from_str(&call_tool(&e, "run", "list_projects", &json!({ "query": "alpha" }))).unwrap();
        assert_eq!(found["projects"].as_array().unwrap().len(), 1);
        let listed: Value = serde_json::from_str(&call_tool(&e, "run", "list_sessions", &json!({ "project": "alpha app" }))).unwrap();
        let ids: Vec<&str> = listed["sessions"].as_array().unwrap().iter().filter_map(|s| s["id"].as_str()).collect();
        assert_eq!(ids, ["s1"], "filters by project name and hides assistant threads");
        assert_eq!(listed["sessions"][0]["messages"], 2);
        let hit: Value = serde_json::from_str(&call_tool(&e, "run", "search_sessions", &json!({ "query": "CHAT s2" }))).unwrap();
        assert_eq!(hit["sessions"][0]["id"], "s2");
    }
}
