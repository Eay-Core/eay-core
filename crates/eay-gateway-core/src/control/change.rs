//! `standard`-mode tools: change prefs, custom themes, toggles and existing combos. Never create or
//! delete (that is `god` mode) and never touch the assistant itself.

use super::{guard_self, ASSISTANT_AGENT};
use crate::engine::{ActivityMeta, GatewayEngine};
use serde_json::{json, Map, Value};

/// Prefs the workspace syncs to the gateway (`SYNCED_PREF_KEYS` in eay-workspace `prefSync.ts`).
pub const SYNCED_PREF_KEYS: [&str; 6] = [
    "eay_project_order_v1",
    "eay_hidden_projects_v1",
    "eay_prompt_templates_v1",
    "eay_agent_characters_v1",
    "eay_agent_personality_prefs_v1",
    "eay_workspace_custom_themes_v1",
];
pub(super) const CUSTOM_THEMES_KEY: &str = "eay_workspace_custom_themes_v1";

/// `WorkspaceTheme.palette` in eay-workspace `types/theme.ts`; the last three are optional.
pub const PALETTE_KEYS: [&str; 12] = [
    "bgCanvas",
    "bgSurface",
    "bgElevated",
    "bgHover",
    "bgCode",
    "borderSubtle",
    "borderStrong",
    "textPrimary",
    "textSecondary",
    "textMuted",
    "accent",
    "accentFg",
];
const PALETTE_OPTIONAL: [&str; 2] = ["accentSecondary", "accentTertiary"];
const DENSITY: [&str; 2] = ["compact", "comfortable"];
const RADIUS: [&str; 3] = ["sharp", "balanced", "soft"];
const FONT_UI: [&str; 8] = ["Plus Jakarta Sans", "Manrope", "DM Sans", "Outfit", "Bricolage Grotesque", "Urbanist", "Public Sans", "Lora"];
const FONT_MONO: [&str; 4] = ["JetBrains Mono", "IBM Plex Mono", "Fira Code", "Space Mono"];

pub fn specs() -> Vec<(&'static str, &'static str, Value)> {
    let palette: Map<String, Value> = PALETTE_KEYS
        .iter()
        .chain(PALETTE_OPTIONAL.iter())
        .map(|k| (k.to_string(), json!({ "type": "string", "description": "#rrggbb" })))
        .collect();
    let name =
        |what: &str| json!({ "type": "object", "properties": { "name": { "type": "string", "description": what } }, "required": ["name"] });
    vec![
        (
            "set_pref",
            "Replace one synced workspace pref (read it first with get_prefs).",
            json!({ "type": "object", "properties": {
                "key": { "type": "string", "enum": SYNCED_PREF_KEYS }, "value": { "description": "The full new JSON value." } }, "required": ["key", "value"] }),
        ),
        (
            "save_custom_theme",
            "Create or update a custom theme (matched by name) and optionally apply it. Colors are #rrggbb.",
            json!({ "type": "object", "properties": {
                "name": { "type": "string" },
                "description": { "type": "string" },
                "is_dark": { "type": "boolean" },
                "palette": { "type": "object", "properties": palette, "required": PALETTE_KEYS },
                "density": { "type": "string", "enum": DENSITY },
                "radius": { "type": "string", "enum": RADIUS },
                "font_ui": { "type": "string", "enum": FONT_UI },
                "font_mono": { "type": "string", "enum": FONT_MONO },
                "apply": { "type": "boolean", "description": "Switch to it right away (default true)." } },
                "required": ["name", "is_dark", "palette"] }),
        ),
        ("toggle_agent", "Turn a saved agent on or off.", name("Agent name.")),
        ("toggle_skill", "Turn a skill on or off.", name("Skill name.")),
        ("toggle_mcp_server", "Turn an external MCP server on or off.", name("MCP server name.")),
        (
            "save_combo",
            "Change the models of an existing combo, in the order to try them.",
            json!({ "type": "object", "properties": {
                "name": { "type": "string" }, "targets": { "type": "array", "items": { "type": "string" } } }, "required": ["name", "targets"] }),
        ),
    ]
}

pub fn call(engine: &GatewayEngine, run_id: &str, tool: &str, args: &Value) -> Result<Value, String> {
    let s = &engine.store;
    let name = || args["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| "Error: `name` is required".to_string());
    match tool {
        "set_pref" => {
            let key = args["key"].as_str().unwrap_or("");
            if !SYNCED_PREF_KEYS.contains(&key) {
                return Err(format!("Error: `key` must be one of {}", SYNCED_PREF_KEYS.join(", ")));
            }
            let value = args.get("value").filter(|v| !v.is_null()).ok_or("Error: `value` is required")?;
            s.set_workspace_pref(key, value)?;
            emit(engine, run_id, json!({ "kind": "reload_prefs", "keys": [key] }));
            Ok(json!({ "ok": true, "key": key }))
        }
        "save_custom_theme" => {
            let theme = build_theme(args)?;
            let mut themes = s.workspace_prefs().get(CUSTOM_THEMES_KEY).and_then(Value::as_array).cloned().unwrap_or_default();
            match themes.iter_mut().find(|t| t["id"] == theme["id"]) {
                Some(t) => *t = theme.clone(),
                None => themes.push(theme.clone()),
            }
            s.set_workspace_pref(CUSTOM_THEMES_KEY, &Value::Array(themes))?;
            emit(engine, run_id, json!({ "kind": "reload_prefs", "keys": [CUSTOM_THEMES_KEY] }));
            if args["apply"].as_bool() != Some(false) {
                emit(engine, run_id, json!({ "kind": "set_theme", "theme": theme["id"] }));
            }
            Ok(json!({ "ok": true, "theme_id": theme["id"] }))
        }
        "toggle_agent" => {
            let n = name()?;
            guard_self(n)?;
            let a = s.toggle_agent(n)?;
            Ok(json!({ "ok": true, "agent": a.name, "enabled": a.enabled }))
        }
        "toggle_skill" => {
            let k = s.toggle_skill(name()?)?;
            Ok(json!({ "ok": true, "skill": k.name, "enabled": k.enabled }))
        }
        "toggle_mcp_server" => {
            let m = s.toggle_mcp_server(name()?)?;
            crate::mcp::shutdown_server(&m.name);
            Ok(json!({ "ok": true, "server": m.name, "enabled": m.enabled }))
        }
        "save_combo" => {
            let n = name()?;
            if !s.list_combos().contains_key(n) {
                return Err(format!("No combo named `{n}`; creating combos needs god mode."));
            }
            let targets: Vec<String> = args["targets"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect())
                .unwrap_or_default();
            if targets.is_empty() {
                return Err("Error: a combo needs at least one model".into());
            }
            s.save_combo(n, &targets)?;
            Ok(json!({ "ok": true, "combo": n, "targets": targets }))
        }
        _ => Err(format!("Error: unknown eay_control tool `{tool}`")),
    }
}

pub(super) fn emit(engine: &GatewayEngine, run_id: &str, ui: Value) {
    let message = format!("UI: {}", ui["kind"].as_str().unwrap_or(""));
    let meta = ActivityMeta { action: Some("UI".into()), ui: Some(ui), ..Default::default() };
    engine.activity.emit_with_meta(run_id, None, Some(ASSISTANT_AGENT), "ui_action", message, None, None, Some(meta));
}

fn is_hex(v: &str) -> bool {
    v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// A full `WorkspaceTheme` from the tool input, or the first problem found.
fn build_theme(args: &Value) -> Result<Value, String> {
    let name = args["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= 40)
        .ok_or("Error: `name` must be 1-40 characters")?;
    let is_dark = args["is_dark"].as_bool().ok_or("Error: `is_dark` (true/false) is required")?;
    let given = args["palette"].as_object().ok_or("Error: `palette` is required")?;
    let mut palette = Map::new();
    for key in PALETTE_KEYS.iter().chain(PALETTE_OPTIONAL.iter()) {
        match given.get(*key).and_then(Value::as_str) {
            Some(v) if is_hex(v) => {
                palette.insert(key.to_string(), json!(v.to_ascii_uppercase()));
            }
            Some(v) => return Err(format!("Error: palette.{key} `{v}` is not a #rrggbb color")),
            None if PALETTE_KEYS.contains(key) => return Err(format!("Error: palette.{key} is missing")),
            None => {}
        }
    }
    let pick = |field: &str, allowed: &[&str], default: &str| -> Result<String, String> {
        match args[field].as_str() {
            None => Ok(default.to_string()),
            Some(v) if allowed.contains(&v) => Ok(v.to_string()),
            Some(v) => Err(format!("Error: {field} `{v}` must be one of {}", allowed.join(", "))),
        }
    };
    let slug: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let slug = slug.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    Ok(json!({
        "id": format!("custom-{}", if slug.is_empty() { "theme" } else { &slug }),
        "name": name,
        "description": args["description"].as_str().unwrap_or("Made by the workspace assistant"),
        "isDark": is_dark,
        "isCustom": true,
        "palette": palette,
        "density": pick("density", &DENSITY, "comfortable")?,
        "radius": pick("radius", &RADIUS, "balanced")?,
        "fontUI": pick("font_ui", &FONT_UI, "Plus Jakarta Sans")?,
        "fontMono": pick("font_mono", &FONT_MONO, "JetBrains Mono")?,
    }))
}
