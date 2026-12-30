//! The few Telegram Bot API calls the bot needs.

use serde_json::Value;
use std::time::Duration;

/// Used when `EAY_TELEGRAM_API_BASE` does not name a self-hosted Bot API server.
const API_BASE: &str = "https://api.telegram.org";
const ATTEMPTS: u32 = 3;

pub(super) struct Api {
    http: reqwest::Client,
    base: String,
}

#[derive(Debug)]
pub(super) struct ApiError {
    /// HTTP-like code from Telegram; 0 when it could not be reached.
    pub code: u64,
    pub message: String,
    pub retry_after: Option<u64>,
}

impl Api {
    pub(super) fn new(http: reqwest::Client, token: &str) -> Self {
        let base = std::env::var("EAY_TELEGRAM_API_BASE").ok().filter(|b| !b.trim().is_empty()).unwrap_or_else(|| API_BASE.into());
        Self { http, base: format!("{}/bot{token}", base.trim().trim_end_matches('/')) }
    }

    /// Calls a method, trying again when Telegram asks to wait or cannot be reached.
    pub(super) async fn call(&self, method: &str, body: Value) -> Result<Value, ApiError> {
        let mut attempt = 1;
        loop {
            let err = match self.once(method, &body, Duration::from_secs(20)).await {
                Ok(v) => return Ok(v),
                Err(e) => e,
            };
            let wait = err.retry_after.or((err.code == 0).then_some(2));
            match wait {
                Some(secs) if attempt < ATTEMPTS => tokio::time::sleep(Duration::from_secs(secs.min(60))).await,
                _ => return Err(err),
            }
            attempt += 1;
        }
    }

    pub(super) async fn once(&self, method: &str, body: &Value, timeout: Duration) -> Result<Value, ApiError> {
        // The URL holds the token, so it must never end up in an error.
        let unreachable =
            |e: reqwest::Error| ApiError { code: 0, message: format!("Could not reach Telegram: {}", e.without_url()), retry_after: None };
        let resp = self.http.post(format!("{}/{method}", self.base)).timeout(timeout).json(body).send().await.map_err(unreachable)?;
        let status = u64::from(resp.status().as_u16());
        let mut reply: Value = resp.json().await.map_err(unreachable)?;
        if reply["ok"] == true {
            return Ok(reply["result"].take());
        }
        let code = reply["error_code"].as_u64().unwrap_or(status);
        let message = match code {
            401 | 404 => "Telegram does not accept this token. Copy it again from @BotFather.".into(),
            409 => "Another program is reading this bot's messages. Stop it, or create a new bot for EAY.".into(),
            _ => format!("Telegram: {}", reply["description"].as_str().unwrap_or("unknown error")),
        };
        Err(ApiError { code, message, retry_after: reply["parameters"]["retry_after"].as_u64() })
    }
}
