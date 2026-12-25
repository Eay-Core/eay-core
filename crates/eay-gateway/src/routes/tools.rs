use crate::error::GatewayError;
use axum::{
    extract::{Path, Query},
    http::{header, HeaderMap},
    Json,
};
use eay_gateway_core::connect::{self, ConnectError, Dirs};
use serde::Deserialize;
use serde_json::{json, Value};

impl From<ConnectError> for GatewayError {
    fn from(e: ConnectError) -> Self {
        let msg = e.to_string();
        match e {
            ConnectError::UnknownTool(_) => Self::NotFound(msg),
            ConnectError::NotConnected(_) | ConnectError::Edited(_) => Self::Conflict(msg),
            ConnectError::Io(_) => Self::Internal(msg),
            ConnectError::NotInstalled(_) | ConnectError::BadRequest(_) | ConnectError::BadConfig { .. } => Self::BadRequest(msg),
        }
    }
}

/// The address this request came in on, which a tool on this machine can use too. None for a request
/// that did not use a loopback name: the tools may not reach the gateway under it.
fn own_url(headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    super::is_loopback_host(headers).then(|| format!("http://{host}"))
}

#[derive(Deserialize)]
pub struct ToolsQuery {
    base_url: Option<String>,
}

pub async fn handle_list_tools(headers: HeaderMap, Query(q): Query<ToolsQuery>) -> Result<Json<Value>, GatewayError> {
    let url = q.base_url.or_else(|| own_url(&headers)).unwrap_or_default();
    Ok(Json(json!({ "tools": connect::list(&Dirs::from_env()?, &url) })))
}

#[derive(Deserialize)]
pub struct ConnectToolPayload {
    /// Virtual key the tool should send.
    key: Option<String>,
    base_url: Option<String>,
}

pub async fn handle_connect_tool(
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<ConnectToolPayload>,
) -> Result<Json<Value>, GatewayError> {
    let url = payload
        .base_url
        .or_else(|| own_url(&headers))
        .ok_or_else(|| GatewayError::BadRequest("Send base_url: the address tools on the gateway's machine can reach it on".into()))?;
    Ok(Json(json!({ "tool": connect::connect(&Dirs::from_env()?, &id, &url, payload.key.as_deref())? })))
}

#[derive(Deserialize)]
pub struct DisconnectToolPayload {
    /// Also replace values that were edited after connecting.
    #[serde(default)]
    force: bool,
}

pub async fn handle_disconnect_tool(
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<DisconnectToolPayload>,
) -> Result<Json<Value>, GatewayError> {
    let url = own_url(&headers).unwrap_or_default();
    Ok(Json(json!({ "tool": connect::disconnect(&Dirs::from_env()?, &id, &url, payload.force)? })))
}
