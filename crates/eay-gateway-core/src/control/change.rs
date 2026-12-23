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
/// `ThemeFx` in eay-workspace `types/theme.ts` / `lib/theme/themeFx.ts`: (field, allowed values).
const FX_ENUMS: [(&str, &[&str]); 8] = [
    (
        "pattern",
        &["none", "dots", "grid", "blueprint", "stripes", "crosshatch", "checker", "waves", "halftone", "topo", "scanlines", "noise"],
    ),
    ("gradient", &["solid", "linear", "radial", "conic", "mesh"]),
    ("borderStyle", &["solid", "dashed", "glow"]),
    ("shadow", &["flat", "soft", "hard", "glow"]),
    ("iconStyle", &["colorful", "monochrome", "accent", "duotone"]),
    ("iconStroke", &["thin", "regular", "bold"]),
    ("scrollbar", &["thin", "accent", "hidden"]),
    ("focusRing", &["accent", "glow"]),
];
/// (field, min, max) for the numeric fx fields.
const FX_NUMBERS: [(&str, i64, i64); 5] =
    [("patternSize", 8, 96), ("patternOpacity", 0, 100), ("gradientAngle", 0, 360), ("gradientIntensity", 0, 100), ("borderWidth", 0, 2)];
/// fx fields that take `accent`, `border` or #rrggbb.
const FX_COLORS: [&str; 3] = ["patternColor", "selection", "caret"];

/// `ThemeSyntaxPalette` in eay-workspace `types/theme.ts`; all or nothing.
const SYNTAX_KEYS: [&str; 10] = ["keyword", "string", "comment", "number", "type", "function", "property", "tag", "attr", "operator"];

pub fn specs() -> Vec<(&'static str, &'static str, Value)> {
    let palette: Map<String, Value> = PALETTE_KEYS
        .iter()
        .chain(PALETTE_OPTIONAL.iter())
        .map(|k| (k.to_string(), json!({ "type": "string", "description": "#rrggbb" })))
        .collect();
    let syntax: Map<String, Value> =
        SYNTAX_KEYS.iter().map(|k| (k.to_string(), json!({ "type": "string", "description": "#rrggbb" }))).collect();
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
            "Create or update a custom theme preset and optionally apply it. Pass `id` (from get_prefs eay_workspace_custom_themes_v1) to edit or rename one; otherwise it matches by name or makes a new one. Colors are #rrggbb.",
            json!({ "type": "object", "properties": {
                "id": { "type": "string", "description": "Existing custom theme id to update." },
                "name": { "type": "string" },
                "description": { "type": "string" },
                "is_dark": { "type": "boolean" },
                "palette": { "type": "object", "properties": palette, "required": PALETTE_KEYS },
                "syntax": { "type": "object", "description": "Code highlight colors.", "properties": syntax, "required": SYNTAX_KEYS },
                "glass": { "type": "boolean", "description": "Frosted liquid-glass surfaces." },
                "colorful": { "type": "boolean", "description": "Use the secondary/tertiary accents across the UI." },
                "fx": fx_schema(),
                "density": { "type": "string", "enum": DENSITY },
                "radius": { "type": "string", "enum": RADIUS },
                "font_ui": { "type": "string", "enum": FONT_UI },
                "font_mono": { "type": "string", "enum": FONT_MONO },
                "apply": { "type": "boolean", "description": "Switch to it right away (default true)." } },
                "required": ["name", "is_dark", "palette"] }),
        ),
        (
            "set_project_folder",
            "Point a project at another folder (absolute path), e.g. when list_projects shows `folder_missing`.",
            json!({ "type": "object", "properties": {
                "id": { "type": "string", "description": "Project id." },
                "root": { "type": "string", "description": "Absolute path of an existing folder." } }, "required": ["id", "root"] }),
        ),
        ("toggle_agent", "Turn a saved agent on or off.", name("Agent name.")),
        (
            "save_agent",
            "Create or update a saved agent profile. `name` must use only ASCII letters, digits, '-' or '_'. When updating an existing agent, omitted optional fields keep their current values.",
            json!({ "type": "object", "properties": {
                "name": { "type": "string", "description": "Slug name using letters, digits, '-' or '_' (e.g. 'frontend-architect')." },
                "description": { "type": "string", "description": "Short summary of what this agent does." },
                "model": { "type": "string", "description": "Model id from list_models (e.g. 'auto', 'auto/fast', 'cc/claude-…'). Defaults to 'auto'." },
                "personality": { "type": "string", "description": "System prompt / role instructions for this agent." },
                "skills": { "type": "array", "items": { "type": "string" }, "description": "Installed skill names to attach." },
                "mcp": { "type": "array", "items": { "type": "string" }, "description": "External MCP server names to attach." },
                "temperature": { "type": "number", "description": "Optional sampling temperature (0.0-2.0)." },
                "max_tokens": { "type": "integer", "description": "Optional max output tokens." },
                "enabled": { "type": "boolean", "description": "Whether the agent is enabled (default true)." } },
                "required": ["name"] }),
        ),
        (
            "save_team",
            "Create or update a multi-agent team. Every member must already exist as a saved agent (create missing agents first with save_agent). Pass `id` (tm_…) to update an existing team.",
            json!({ "type": "object", "properties": {
                "id": { "type": "string", "description": "Existing team id (tm_…) to update; omit to create a new team." },
                "name": { "type": "string", "description": "Team slug using letters, digits, '-' or '_' (max 64 chars)." },
                "lead": { "type": "string", "description": "Name of the lead agent (must be in `members`; defaults to first member)." },
                "members": { "type": "array", "items": { "type": "string" }, "description": "1-12 saved agent names in this team." } },
                "required": ["name", "members"] }),
        ),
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
            let mut themes = s.workspace_prefs().get(CUSTOM_THEMES_KEY).and_then(Value::as_array).cloned().unwrap_or_default();
            let mut theme = build_theme(args)?;
            // Presets made in the app carry a random id suffix, so match an existing one by id, then by name.
            let wanted = args["id"].as_str().map(str::trim).filter(|v| !v.is_empty());
            if let Some(id) = wanted {
                if !themes.iter().any(|t| t["id"] == id) {
                    return Err(format!("No custom theme `{id}`."));
                }
                theme["id"] = json!(id);
            } else if let Some(t) =
                themes.iter().find(|t| t["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(theme["name"].as_str().unwrap_or(""))))
            {
                theme["id"] = t["id"].clone();
            }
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
        "set_project_folder" => {
            let id = args["id"].as_str().map(str::trim).unwrap_or("");
            let p = s.get_project(id).ok_or_else(|| format!("No project `{id}`."))?;
            let root = crate::workspace::prepare_root(args["root"].as_str().unwrap_or(""), false)?;
            let p = s.save_project(Some(&p.id), &p.name, &p.instructions, &p.metadata, Some(&root))?;
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "projects" }));
            Ok(json!({ "ok": true, "project_id": p.id, "root": p.root }))
        }
        "toggle_agent" => {
            let n = name()?;
            guard_self(n)?;
            let a = s.toggle_agent(n)?;
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "agents" }));
            Ok(json!({ "ok": true, "agent": a.name, "enabled": a.enabled }))
        }
        "save_agent" => {
            let n = name()?;
            guard_self(n)?;
            let existing = s.get_agent(n);
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| existing.as_ref().map(|a| a.description.clone()).unwrap_or_default());
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(String::from)
                .unwrap_or_else(|| existing.as_ref().map(|a| a.model.clone()).unwrap_or_else(|| "auto".into()));
            let personality = args
                .get("personality")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| existing.as_ref().map(|a| a.personality.clone()).unwrap_or_default());
            let skills: Vec<String> = match args.get("skills").and_then(Value::as_array) {
                Some(arr) => arr.iter().filter_map(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(String::from).collect(),
                None => existing.as_ref().map(|a| a.skills.clone()).unwrap_or_default(),
            };
            let mcp: Vec<String> = match args.get("mcp").and_then(Value::as_array) {
                Some(arr) => arr.iter().filter_map(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(String::from).collect(),
                None => existing.as_ref().map(|a| a.mcp.clone()).unwrap_or_default(),
            };
            let temperature = match args.get("temperature") {
                Some(Value::Null) => None,
                Some(v) => v.as_f64().or_else(|| existing.as_ref().and_then(|a| a.temperature)),
                None => existing.as_ref().and_then(|a| a.temperature),
            };
            let max_tokens = match args.get("max_tokens") {
                Some(Value::Null) => None,
                Some(v) => v.as_u64().or_else(|| existing.as_ref().and_then(|a| a.max_tokens)),
                None => existing.as_ref().and_then(|a| a.max_tokens),
            };
            let enabled =
                args.get("enabled").and_then(Value::as_bool).unwrap_or_else(|| existing.as_ref().map(|a| a.enabled).unwrap_or(true));
            let tool_policy = existing.as_ref().map(|a| a.tool_policy.clone()).unwrap_or_default();
            let a = s.save_agent(n, &description, &model, &skills, &personality, temperature, max_tokens, &tool_policy, enabled, &mcp)?;
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "agents" }));
            Ok(json!({
                "ok": true,
                "created": existing.is_none(),
                "agent": { "name": a.name, "description": a.description, "model": a.model, "skills": a.skills, "mcp": a.mcp, "enabled": a.enabled }
            }))
        }
        "save_team" => {
            let n = name()?;
            let id = args["id"].as_str().map(str::trim).filter(|v| !v.is_empty());
            let members: Vec<String> = args["members"]
                .as_array()
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(String::from).collect())
                .unwrap_or_default();
            for m in &members {
                guard_self(m)?;
            }
            let lead = args["lead"].as_str().map(str::trim).unwrap_or("");
            if !lead.is_empty() {
                guard_self(lead)?;
            }
            let t = s.save_team(id, n, lead, &members)?;
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "teams" }));
            Ok(json!({
                "ok": true,
                "created": id.is_none(),
                "team": { "id": t.id, "name": t.name, "lead": t.lead, "members": t.members }
            }))
        }
        "toggle_skill" => {
            let k = s.toggle_skill(name()?)?;
            emit(engine, run_id, json!({ "kind": "reload_data", "what": "skills" }));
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

fn fx_schema() -> Value {
    let mut props = Map::new();
    for (k, vals) in FX_ENUMS {
        props.insert(k.into(), json!({ "type": "string", "enum": vals }));
    }
    for (k, min, max) in FX_NUMBERS {
        props.insert(k.into(), json!({ "type": "integer", "minimum": min, "maximum": max }));
    }
    for k in FX_COLORS {
        props.insert(k.into(), json!({ "type": "string", "description": "`accent`, `border` or #rrggbb" }));
    }
    json!({ "type": "object", "description": "Effects: background pattern and gradient, borders, shadow depth, icon color/stroke, selection, caret, scrollbar, focus ring. Omit a field to keep the default.", "properties": props })
}

/// The theme `fx` block, or the first invalid field. Values end up in CSS, so only the known shape passes.
fn build_fx(given: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut fx = Map::new();
    for (key, v) in given {
        let k = key.as_str();
        if let Some((_, min, max)) = FX_NUMBERS.iter().find(|(f, ..)| *f == k) {
            match v.as_i64().filter(|n| (*min..=*max).contains(n)) {
                Some(n) => fx.insert(key.clone(), json!(n)),
                None => return Err(format!("Error: fx.{k} must be a whole number {min}-{max}")),
            };
        } else if let Some((_, vals)) = FX_ENUMS.iter().find(|(f, _)| *f == k) {
            match v.as_str().filter(|s| vals.contains(s)) {
                Some(s) => fx.insert(key.clone(), json!(s)),
                None => return Err(format!("Error: fx.{k} must be one of {}", vals.join(", "))),
            };
        } else if FX_COLORS.contains(&k) {
            match v.as_str() {
                Some(c @ ("accent" | "border")) => fx.insert(key.clone(), json!(c)),
                Some(c) if is_hex(c) => fx.insert(key.clone(), json!(c.to_ascii_uppercase())),
                _ => return Err(format!("Error: fx.{k} must be accent, border or #rrggbb")),
            };
        } else {
            return Err(format!("Error: unknown fx field `{k}`"));
        }
    }
    Ok(fx)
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
    let mut syntax = Map::new();
    if let Some(given) = args["syntax"].as_object() {
        for key in SYNTAX_KEYS {
            match given.get(key).and_then(Value::as_str) {
                Some(v) if is_hex(v) => {
                    syntax.insert(key.to_string(), json!(v.to_ascii_uppercase()));
                }
                Some(v) => return Err(format!("Error: syntax.{key} `{v}` is not a #rrggbb color")),
                None => return Err(format!("Error: syntax.{key} is missing")),
            }
        }
    }
    let slug: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let slug = slug.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let mut theme = json!({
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
    });
    for flag in ["glass", "colorful"] {
        if let Some(b) = args[flag].as_bool() {
            theme[flag] = json!(b);
        }
    }
    if let Some(given) = args["fx"].as_object() {
        let fx = build_fx(given)?;
        if !fx.is_empty() {
            theme["fx"] = Value::Object(fx);
        }
    }
    if !syntax.is_empty() {
        theme["syntax"] = Value::Object(syntax);
    }
    Ok(theme)
}
