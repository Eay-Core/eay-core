use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use eay_gateway_core::skills::{marketplace, normalize_name};
use serde::Deserialize;
use serde_json::{json, Value};

mod local;
pub use local::*;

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

pub async fn handle_list_skills(State(engine): State<GatewayEngine>) -> Json<Value> {
    let mut skills = engine.store.list_skills();
    // Auto-enrich any `local:*` skills whose upstream GitHub repo is known in ~/.agents/.skill-lock.json
    if skills.iter().any(|s| s.source.as_deref().is_some_and(|src| src.starts_with("local:"))) {
        let lock_map = load_agents_skill_lock();
        if !lock_map.is_empty() {
            let mut upgraded = false;
            for sk in &skills {
                if sk.source.as_deref().is_some_and(|src| src.starts_with("local:")) {
                    let norm = normalize_name(&sk.name);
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

#[derive(Deserialize)]
pub struct MarketplaceFetchPayload {
    source: String,
    #[serde(alias = "skillId")]
    skill_id: String,
}

pub async fn handle_marketplace_search(
    State(engine): State<GatewayEngine>,
    Query(query): Query<marketplace::SearchParams>,
) -> Result<Json<Value>, GatewayError> {
    Ok(Json(marketplace::search(&engine, &query).await?))
}

pub async fn handle_marketplace_fetch(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<MarketplaceFetchPayload>,
) -> Result<Json<marketplace::RemoteSkill>, GatewayError> {
    Ok(Json(marketplace::fetch(&engine, &payload.source, &payload.skill_id).await?))
}

// ---- Local Device Skill Discovery & Deduplicated Import --------------------

#[cfg(test)]
mod tests;
