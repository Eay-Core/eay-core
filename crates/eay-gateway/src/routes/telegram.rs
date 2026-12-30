//! Telegram bot settings (`/gateway/integrations/telegram*`). The bot itself is in `crate::telegram`.

use crate::error::GatewayError;
use crate::telegram;
use axum::{extract::State, Json};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct ConnectPayload {
    token: String,
}

#[derive(Deserialize)]
pub struct UpdatePayload {
    notify: bool,
}

pub async fn handle_status(State(engine): State<GatewayEngine>) -> Json<Value> {
    Json(telegram::status(&engine.store))
}

/// Whoever opens the link first controls the bot, so only these POST routes return it: a read-only
/// admin token must not be able to get one from the status.
fn with_link(engine: &GatewayEngine, link: String) -> Json<Value> {
    let mut body = telegram::status(&engine.store);
    body["pair_link"] = json!(link);
    Json(body)
}

pub async fn handle_connect(State(engine): State<GatewayEngine>, Json(p): Json<ConnectPayload>) -> Result<Json<Value>, GatewayError> {
    let link = telegram::connect(&engine, &p.token).await.map_err(GatewayError::BadRequest)?;
    Ok(with_link(&engine, link))
}

pub async fn handle_pair(State(engine): State<GatewayEngine>) -> Result<Json<Value>, GatewayError> {
    let link = telegram::new_pair_link(&engine.store).map_err(GatewayError::BadRequest)?;
    Ok(with_link(&engine, link))
}

pub async fn handle_update(State(engine): State<GatewayEngine>, Json(p): Json<UpdatePayload>) -> Result<Json<Value>, GatewayError> {
    telegram::set_notify(&engine.store, p.notify)?;
    Ok(Json(telegram::status(&engine.store)))
}

pub async fn handle_disconnect(State(engine): State<GatewayEngine>) -> Result<Json<Value>, GatewayError> {
    telegram::disconnect(&engine.store)?;
    Ok(Json(telegram::status(&engine.store)))
}
