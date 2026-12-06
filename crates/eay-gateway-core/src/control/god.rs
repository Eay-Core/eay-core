//! `god`-mode tools: create and delete. Each still goes through the assistant's approval setting.

use super::change::{emit, CUSTOM_THEMES_KEY};
use super::guard_self;
use crate::engine::GatewayEngine;
use serde_json::{json, Value};

pub fn specs() -> Vec<(&'static str, &'static str, Value)> {
    let by = |field: &str, what: &str| json!({ "type": "object", "properties": { field: { "type": "string", "description": what } }, "required": [field] });
    let targets = json!({ "type": "object", "properties": {
        "name": { "type": "string", "description": "One word, no '/' or spaces." },
        "targets": { "type": "array", "items": { "type": "string" } } }, "required": ["name", "targets"] });
    vec![
        ("create_project", "Create a project, optionally on a folder (absolute path).",
            json!({ "type": "object", "properties": {
                "name": { "type": "string" }, "instructions": { "type": "string" },
                "root": { "type": "string", "description": "Absolute folder path." },
                "create_folder": { "type": "boolean", "description": "Create `root` if it does not exist." } }, "required": ["name"] })),
        ("delete_project", "Delete a project. Its sessions, tasks and usage stay but stop belonging to it.", by("id", "Project id.")),
        ("delete_session", "Delete a chat session for good.", by("id", "Session id.")),
        ("create_combo", "Create a new combo.", targets),
        ("delete_combo", "Delete a combo.", by("name", "Combo name.")),
        ("add_mcp_server", "Add an external MCP server: `stdio` runs `command` with `args`, `http` connects to `url`. It can run programs on this machine, so confirm with the user first.",
            json!({ "type": "object", "properties": {
                "name": { "type": "string" }, "transport": { "type": "string", "enum": ["stdio", "http"] },
                "command": { "type": "string" }, "args": { "type": "array", "items": { "type": "string" } }, "url": { "type": "string" } },
                "required": ["name", "transport"] })),
        ("delete_mcp_server", "Remove an external MCP server.", by("name", "MCP server name.")),
        ("delete_custom_theme", "Delete a custom theme.", by("id", "Theme id (custom-…).")),
        ("delete_agent", "Delete a saved agent profile.", by("name", "Agent name.")),
        ("delete_team", "Delete a saved team.", by("id", "Team id (tm_…).")),
    ]
}

pub fn call(engine: &GatewayEngine, run_id: &str, tool: &str, args: &Value) -> Result<Value, String> {
    let s = &engine.store;
    let arg = |k: &str| args[k].as_str().map(str::trim).filter(|v| !v.is_empty()).ok_or_else(|| format!("Error: `{k}` is required"));
    let gone = |what: &str, key: &str| Err(format!("No {what} `{}`.", args[key].as_str().unwrap_or("")));
    match tool {
        "create_project" => {
            let root = args["root"].as_str().map(str::trim).filter(|r| !r.is_empty());
            let root = root.map(|r| crate::workspace::prepare_root(r, args["create_folder"].as_bool() == Some(true))).transpose()?;
            let p = s.save_project(None, arg("name")?, args["instructions"].as_str().unwrap_or(""), &Value::Null, root.as_deref())?;
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "projects" }));
            Ok(json!({ "ok": true, "project_id": p.id, "name": p.name, "root": p.root }))
        }
        "delete_project" => {
            if !s.delete_project(arg("id")?)? {
                return gone("project", "id");
            }
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "projects" }));
            Ok(json!({ "ok": true }))
        }
        "delete_session" => {
            if !s.delete_workspace_session(arg("id")?)? {
                return gone("session", "id");
            }
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "sessions" }));
            Ok(json!({ "ok": true }))
        }
        "create_combo" => {
            let name = arg("name")?;
            if name.contains('/') || name.contains(char::is_whitespace) {
                return Err("Error: combo name must be one word without '/' or spaces".into());
            }
            if s.list_combos().contains_key(name) {
                return Err(format!("Combo `{name}` already exists; use save_combo to change it."));
            }
            let targets: Vec<String> = args["targets"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect())
                .unwrap_or_default();
            if targets.is_empty() {
                return Err("Error: a combo needs at least one model".into());
            }
            s.save_combo(name, &targets)?;
            Ok(json!({ "ok": true, "combo": name, "targets": targets }))
        }
        "delete_combo" => {
            if !s.delete_combo(arg("name")?)? {
                return gone("combo", "name");
            }
            Ok(json!({ "ok": true }))
        }
        "add_mcp_server" => {
            let name = arg("name")?;
            if s.get_mcp_server(name).is_some() {
                return Err(format!("MCP server `{name}` already exists."));
            }
            let transport = arg("transport")?;
            let cmd_args: Vec<String> =
                args["args"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
            let m = s.save_mcp_server(
                name,
                transport,
                args["command"].as_str(),
                &cmd_args,
                &Default::default(),
                args["url"].as_str(),
                &Default::default(),
                true,
            )?;
            Ok(json!({ "ok": true, "server": m.name, "transport": m.transport }))
        }
        "delete_mcp_server" => {
            let name = arg("name")?;
            let deleted = s.delete_mcp_server(name)?;
            crate::mcp::shutdown_server(name);
            if !deleted {
                return gone("MCP server", "name");
            }
            Ok(json!({ "ok": true }))
        }
        "delete_custom_theme" => {
            let id = arg("id")?;
            let mut themes = s.workspace_prefs().get(CUSTOM_THEMES_KEY).and_then(Value::as_array).cloned().unwrap_or_default();
            let before = themes.len();
            themes.retain(|t| t["id"] != id);
            if themes.len() == before {
                return gone("custom theme", "id");
            }
            s.set_workspace_pref(CUSTOM_THEMES_KEY, &Value::Array(themes))?;
            emit(engine, run_id, json!({ "kind": "reload_prefs", "keys": [CUSTOM_THEMES_KEY] }));
            Ok(json!({ "ok": true }))
        }
        "delete_agent" => {
            let name = arg("name")?;
            guard_self(name)?;
            if !s.delete_agent(name)? {
                return gone("agent", "name");
            }
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "agents" }));
            Ok(json!({ "ok": true }))
        }
        "delete_team" => {
            let id = arg("id")?;
            if !s.delete_team(id)? {
                return gone("team", "id");
            }
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "teams" }));
            Ok(json!({ "ok": true }))
        }
        _ => Err(format!("Error: unknown eay_control tool `{tool}`")),
    }
}
