//! Telegram bot: chat with an agent, answer approvals and hear about finished tickets from a phone.
//! The gateway fetches messages itself (long polling), so it needs no public address. One private
//! chat is linked with a one-time code; messages and button presses from anyone else are ignored.

mod api;
mod bot;

pub use bot::run;

use api::Api;
use eay_gateway_core::engine::GatewayEngine;
use eay_gateway_core::store::GatewayStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Mutex, PoisonError};

const CONFIG_KEY: &str = "telegram_integration";
const ERROR_KEY: &str = "telegram_error";
const OFFSET_KEY: &str = "telegram_offset";
/// Works without any setup: it can find projects, sessions and tickets by itself.
const DEFAULT_MODEL: &str = "agent/eay-assistant";

/// Stored encrypted as one setting. Never send this to a client; `status` is the public view.
#[derive(Clone, Serialize, Deserialize)]
struct Config {
    token: String,
    bot_username: String,
    /// One-time code that links the next private chat which sends it.
    pair_code: Option<String>,
    /// The linked private chat, which has the same id as its user.
    chat_id: Option<i64>,
    linked_name: Option<String>,
    /// Also report approvals and finished tickets that were not started from Telegram.
    notify: bool,
    model: String,
    project: Option<String>,
    session_id: String,
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn load(store: &GatewayStore) -> Option<Config> {
    let raw = store.get_setting(CONFIG_KEY).filter(|r| !r.is_empty())?;
    serde_json::from_str(&store.cipher.decrypt(&raw).ok()?).ok()
}

/// The routes and the bot both change the config, so every read-change-write goes through here.
fn update(store: &GatewayStore, change: impl FnOnce(Option<Config>) -> Option<Config>) -> Result<(), String> {
    static WRITING: Mutex<()> = Mutex::new(());
    let _guard = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let value = match change(load(store)) {
        Some(cfg) => store.cipher.encrypt(&serde_json::to_string(&cfg).map_err(|e| e.to_string())?)?,
        None => String::new(),
    };
    store.set_setting(CONFIG_KEY, &value)
}

/// Whether a bot is set up; `--idle-exit` must not stop a gateway that waits for its messages.
pub fn connected(store: &GatewayStore) -> bool {
    store.get_setting(CONFIG_KEY).is_some_and(|v| !v.is_empty())
}

pub fn status(store: &GatewayStore) -> Value {
    let cfg = load(store);
    json!({
        "connected": cfg.is_some(),
        "bot_username": cfg.as_ref().map(|c| &c.bot_username),
        "linked": cfg.as_ref().is_some_and(|c| c.chat_id.is_some()),
        "linked_name": cfg.as_ref().and_then(|c| c.linked_name.as_ref()),
        "pairing": cfg.as_ref().is_some_and(|c| c.pair_code.is_some()),
        "notify": cfg.as_ref().is_some_and(|c| c.notify),
        "error": store.get_setting(ERROR_KEY).filter(|e| cfg.is_some() && !e.is_empty()),
    })
}

/// Checks the token with Telegram, stores it and returns the link that connects the user's chat.
pub async fn connect(engine: &GatewayEngine, token: &str) -> Result<String, String> {
    let token = token.trim();
    // It becomes part of the URL path, so only what BotFather hands out gets through.
    let valid = token.split_once(':').is_some_and(|(id, secret)| {
        let safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && !secret.is_empty() && secret.chars().all(safe)
    });
    if !valid {
        return Err("That is not a bot token. Copy the whole token from @BotFather, like 123456:ABC…".into());
    }
    let api = Api::new(engine.http_client.clone(), token);
    let me = api.call("getMe", json!({})).await.map_err(|e| e.message)?;
    let bot_username = me["username"].as_str().ok_or("Telegram did not return the bot's name")?.to_string();
    let hook = api.call("getWebhookInfo", json!({})).await.map_err(|e| e.message)?;
    if hook["url"].as_str().is_some_and(|u| !u.is_empty()) {
        return Err(format!("@{bot_username} already sends its messages to another service (a webhook). Create a new bot for EAY."));
    }
    let commands: Vec<Value> = bot::COMMANDS.iter().map(|(c, d)| json!({ "command": c, "description": d })).collect();
    if let Err(e) = api.call("setMyCommands", json!({ "commands": commands })).await {
        tracing::warn!("[telegram] could not set the command menu: {}", e.message);
    }
    let code = new_id();
    let link = pair_link(&bot_username, &code);
    let cfg = Config {
        token: token.to_string(),
        bot_username,
        pair_code: Some(code),
        chat_id: None,
        linked_name: None,
        notify: true,
        model: DEFAULT_MODEL.into(),
        project: None,
        session_id: format!("telegram-{}", new_id()),
    };
    update(&engine.store, |_| Some(cfg))?;
    engine.store.set_setting(ERROR_KEY, "")?;
    Ok(link)
}

fn pair_link(bot: &str, code: &str) -> String {
    format!("https://t.me/{bot}?start={code}")
}

/// A new one-time link. The chat linked now stays linked until someone uses it.
pub fn new_pair_link(store: &GatewayStore) -> Result<String, String> {
    let mut link = None;
    update(store, |cfg| {
        cfg.map(|mut c| {
            let code = new_id();
            link = Some(pair_link(&c.bot_username, &code));
            c.pair_code = Some(code);
            c
        })
    })?;
    link.ok_or_else(|| "Connect a bot first".into())
}

pub fn set_notify(store: &GatewayStore, notify: bool) -> Result<(), String> {
    update(store, |cfg| cfg.map(|c| Config { notify, ..c }))
}

pub fn disconnect(store: &GatewayStore) -> Result<(), String> {
    update(store, |_| None)
}
