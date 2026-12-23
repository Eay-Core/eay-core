use serde::Serialize;

mod catalog;
mod oauth;
pub use catalog::*;
pub use oauth::*;

pub const OPENAI: &str = "openai";
pub const ANTHROPIC: &str = "anthropic";
/// OpenAI-compatible, but only for embeddings / images / audio; never picked for chat.
pub const MEDIA: &str = "media";
/// Web search / page fetch APIs, served by `/v1/search` and `/v1/fetch`; never picked for chat.
pub const SEARCH: &str = "search";

#[derive(Debug, Clone, Serialize)]
pub struct Provider {
    pub id: &'static str,
    pub alias: &'static str,
    pub name: &'static str,
    pub family: &'static str,
    pub base_url: &'static str,
    pub needs_key: bool,
    pub seed_models: &'static [&'static str],
}

impl Provider {
    /// Whether chat (and `auto`) may route to this provider.
    pub fn serves_chat(&self) -> bool {
        self.family != MEDIA && self.family != SEARCH
    }

    /// Built-in models that can really be requested. The seed of `custom` is only a name hint for the UI.
    pub fn callable_seeds(&self) -> &'static [&'static str] {
        if self.id == "custom" {
            &[]
        } else {
            self.seed_models
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthProviderMeta {
    pub id: &'static str,
    pub alias: &'static str,
    pub name: &'static str,
    pub plan: &'static str,
    pub flow: &'static str,
    pub family: &'static str,
    pub default_model: &'static str,
    pub default_model_free: &'static str,
    pub preferred_auto: &'static [&'static str],
    pub preferred_auto_free: &'static [&'static str],
    pub seed_models: &'static [&'static str],
}

pub fn find_provider_by_id(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

pub fn find_provider_by_alias(alias: &str) -> Option<&'static Provider> {
    if let Some(p) = PROVIDERS.iter().find(|p| p.alias == alias || p.id == alias) {
        return Some(p);
    }
    match alias {
        "km" | "km_api" => find_provider_by_id("moonshot"),
        "qw" | "ds_api" => find_provider_by_id("dashscope"),
        "nim" | "nv_nim" => find_provider_by_id("nvidia"),
        "di" => find_provider_by_id("deepinfra"),
        "mm" => find_provider_by_id("minimax"),
        "glm" => find_provider_by_id("zai"),
        _ => None,
    }
}

pub fn find_oauth_by_id(id: &str) -> Option<&'static OAuthProviderMeta> {
    OAUTH_PROVIDERS.iter().find(|p| p.id == id)
}

pub fn find_oauth_by_alias(alias: &str) -> Option<&'static OAuthProviderMeta> {
    OAUTH_PROVIDERS.iter().find(|p| p.alias == alias)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub provider: String,
    pub model: String,
    pub kind: String, // "apikey" or "oauth"
}

impl Target {
    pub fn public(&self) -> String {
        if let Some(op) = find_oauth_by_id(&self.provider) {
            format!("{}/{}", op.alias, self.model)
        } else if let Some(p) = find_provider_by_id(&self.provider) {
            format!("{}/{}", p.alias, self.model)
        } else {
            format!("{}/{}", self.provider, self.model)
        }
    }
}

pub fn parse_model_string(model_str: &str) -> Result<Target, String> {
    let s = model_str.trim();
    if let Some((alias, model)) = s.split_once('/') {
        if let Some(op) = find_oauth_by_alias(alias) {
            return Ok(Target { provider: op.id.to_string(), model: model.to_string(), kind: "oauth".to_string() });
        }
        if let Some(p) = find_provider_by_alias(alias) {
            return Ok(Target { provider: p.id.to_string(), model: model.to_string(), kind: "apikey".to_string() });
        }
        if let Some(op) = find_oauth_by_id(alias) {
            return Ok(Target { provider: op.id.to_string(), model: model.to_string(), kind: "oauth".to_string() });
        }
        if let Some(p) = find_provider_by_id(alias) {
            return Ok(Target { provider: p.id.to_string(), model: model.to_string(), kind: "apikey".to_string() });
        }
    }
    Err(format!("Unrecognized model format: {}", model_str))
}
