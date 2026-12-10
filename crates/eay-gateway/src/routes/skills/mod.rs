use crate::error::GatewayError;
use axum::{
    extract::{Path, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::{json, Value};

mod local;
mod marketplace;
pub use local::*;
pub use marketplace::*;

#[derive(Deserialize)]
pub struct SaveSkillPayload {
    name: Option<String>,
    #[serde(default)]
    description: String,
    prompt: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    source: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Extracts optional YAML frontmatter (`--- ... ---`) into (name, description, body).
fn parse_skill_frontmatter(raw: &str) -> (Option<String>, Option<String>, String) {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed.strip_prefix("---\n").or_else(|| trimmed.strip_prefix("---\r\n")) else {
        return (None, None, trimmed.trim().to_string());
    };
    let Some(end_idx) = rest.find("\n---") else {
        return (None, None, trimmed.trim().to_string());
    };
    let fm = &rest[..end_idx];
    let after = &rest[end_idx + 4..];
    let body = after.trim_start_matches('\r').trim_start_matches('\n').trim().to_string();

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    for line in fm.lines() {
        let l = line.trim();
        if let Some(val) = l.strip_prefix("name:") {
            let clean = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !clean.is_empty() {
                name = Some(clean.to_string());
            }
        } else if let Some(val) = l.strip_prefix("description:") {
            let clean = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !clean.is_empty() {
                description = Some(clean.to_string());
            }
        }
    }
    (name, description, if body.is_empty() { trimmed.trim().to_string() } else { body })
}

pub async fn handle_list_skills(State(engine): State<GatewayEngine>) -> Json<Value> {
    let mut skills = engine.store.list_skills();
    // Auto-enrich any `local:*` skills whose upstream GitHub repo is known in ~/.agents/.skill-lock.json
    if skills.iter().any(|s| s.source.as_deref().is_some_and(|src| src.starts_with("local:"))) {
        let lock_map = load_agents_skill_lock();
        if !lock_map.is_empty() {
            let mut upgraded = false;
            for sk in &skills {
                if sk.source.as_deref().is_some_and(|src| src.starts_with("local:")) {
                    let norm = normalize_skill_name(&sk.name);
                    if let Some(repo) = lock_map.get(&norm) {
                        if engine.store.save_skill(&sk.name, &sk.description, &sk.prompt, sk.enabled, Some(repo)).is_ok() {
                            upgraded = true;
                        }
                    }
                }
            }
            if upgraded {
                skills = engine.store.list_skills();
            }
        }
    }
    Json(json!({ "skills": skills }))
}

pub async fn handle_save_skill(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<SaveSkillPayload>,
) -> Result<Json<Value>, GatewayError> {
    let name = payload.name.as_deref().unwrap_or("");
    let skill = engine
        .store
        .save_skill(name, &payload.description, &payload.prompt, payload.enabled, payload.source.as_deref())
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "skill": skill })))
}

pub async fn handle_put_skill(
    State(engine): State<GatewayEngine>,
    Path(name): Path<String>,
    Json(payload): Json<SaveSkillPayload>,
) -> Result<Json<Value>, GatewayError> {
    let skill = engine
        .store
        .save_skill(&name, &payload.description, &payload.prompt, payload.enabled, payload.source.as_deref())
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "skill": skill })))
}

pub async fn handle_toggle_skill(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Result<Json<Value>, GatewayError> {
    let skill = engine.store.toggle_skill(&name).map_err(GatewayError::NotFound)?;
    Ok(Json(json!({ "skill": skill })))
}

pub async fn handle_delete_skill(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Json<Value> {
    let deleted = engine.store.delete_skill(&name).unwrap_or(false);
    Json(json!({ "status": if deleted { "deleted" } else { "not_found" } }))
}

// ---- Local Device Skill Discovery & Deduplicated Import --------------------

#[cfg(test)]
mod tests;
