//! The user's own Telegram account (`/gateway/integrations/telegram-account*`): sign in, clean up, folders.
//! No route returns the API hash, the login or a message.

use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use eay_gateway_core::telegram_account::{ChatList, FolderEdit, Status};
use serde::Deserialize;
use serde_json::{json, Value};

type Reply<T> = Result<Json<T>, GatewayError>;

#[derive(Deserialize)]
pub struct LoginPayload {
    api_id: i32,
    api_hash: String,
    phone: String,
}

#[derive(Deserialize)]
pub struct CodePayload {
    code: String,
}

#[derive(Deserialize)]
pub struct PasswordPayload {
    password: String,
}

#[derive(Deserialize)]
pub struct RemovePayload {
    chat_ids: Vec<String>,
}

#[derive(Deserialize)]
pub struct ChatsQuery {
    #[serde(default)]
    refresh: bool,
}

fn status(engine: &GatewayEngine) -> Json<Status> {
    Json(engine.telegram.status(&engine.store))
}

pub async fn handle_status(State(engine): State<GatewayEngine>) -> Json<Status> {
    status(&engine)
}

pub async fn handle_login(State(engine): State<GatewayEngine>, Json(p): Json<LoginPayload>) -> Reply<Status> {
    engine.telegram.start_login(&engine.store, p.api_id, &p.api_hash, &p.phone).await.map_err(GatewayError::BadRequest)?;
    Ok(status(&engine))
}

pub async fn handle_code(State(engine): State<GatewayEngine>, Json(p): Json<CodePayload>) -> Reply<Status> {
    engine.telegram.submit_code(&engine.store, &p.code).await.map_err(GatewayError::BadRequest)?;
    Ok(status(&engine))
}

pub async fn handle_password(State(engine): State<GatewayEngine>, Json(p): Json<PasswordPayload>) -> Reply<Status> {
    engine.telegram.submit_password(&engine.store, &p.password).await.map_err(GatewayError::BadRequest)?;
    Ok(status(&engine))
}

pub async fn handle_cancel_login(State(engine): State<GatewayEngine>) -> Json<Status> {
    engine.telegram.cancel_login();
    status(&engine)
}

pub async fn handle_disconnect(State(engine): State<GatewayEngine>) -> Reply<Value> {
    let warning = engine.telegram.disconnect(&engine.store).await?;
    Ok(Json(json!({ "connected": false, "warning": warning })))
}

pub async fn handle_chats(State(engine): State<GatewayEngine>, Query(q): Query<ChatsQuery>) -> Reply<ChatList> {
    Ok(Json(engine.telegram.chats(&engine.store, q.refresh).await.map_err(GatewayError::BadRequest)?))
}

pub async fn handle_remove(State(engine): State<GatewayEngine>, Json(p): Json<RemovePayload>) -> Reply<Status> {
    engine.telegram.remove(&engine.store, &p.chat_ids).map_err(GatewayError::BadRequest)?;
    Ok(status(&engine))
}

pub async fn handle_stop(State(engine): State<GatewayEngine>) -> Json<Status> {
    engine.telegram.cancel_job();
    status(&engine)
}

pub async fn handle_edit_folder(State(engine): State<GatewayEngine>, Json(edit): Json<FolderEdit>) -> Reply<ChatList> {
    Ok(Json(engine.telegram.edit_folder(&engine.store, &edit).await.map_err(GatewayError::BadRequest)?))
}

pub async fn handle_delete_folder(State(engine): State<GatewayEngine>, Path(id): Path<i32>) -> Reply<ChatList> {
    Ok(Json(engine.telegram.delete_folder(&engine.store, id).await.map_err(GatewayError::BadRequest)?))
}
