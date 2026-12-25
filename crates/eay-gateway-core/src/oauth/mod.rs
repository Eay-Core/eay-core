//! OAuth login flows, credential refresh and upstream request building for subscription accounts.
//!
//! Each provider owns a module; this file only wires them together and re-exports the public surface.

mod account_test;
pub mod antigravity;
pub mod claude;
pub mod cline;
mod codebuddy;
pub mod codex;
pub mod copilot;
mod credentials;
mod device;
mod error;
pub mod gemini;
pub mod grok;
mod html;
pub mod importers;
pub mod kiro;
mod listener;
mod manager;
mod minimax;
mod muse;
pub mod opencode;
mod subscription;
mod tokens;
pub mod trae;
mod zai;
pub mod zed;

pub use account_test::test_oauth_account;
pub use antigravity::{
    ag_upstream_model, complete_antigravity_flow, start_antigravity_flow, AG_CHAT_BASE, AG_CLIENT_ID, AG_CLIENT_SECRET,
    AG_DEFAULT_THOUGHT_SIGNATURE, AG_USER_AGENT,
};
pub use claude::{complete_claude_pkce_flow, start_claude_pkce_flow};
pub use cline::{cline_bearer, complete_cline_flow, iso_to_ms, start_cline_flow, CLINE_API};
pub use codex::{complete_codex_pkce_flow, start_codex_pkce_flow, OPENAI_CLIENT_ID};
pub use copilot::{complete_copilot_token_flow, poll_copilot_device_flow, start_copilot_device_flow};
pub use credentials::fresh_credential;
pub use device::{kimi_headers, poll_device_flow, start_device_flow};
pub use error::OAuthError;
pub use gemini::{complete_gemini_cli_flow, start_gemini_cli_flow};
pub use grok::{
    grok_device_headers, grok_headers, grok_model_and_effort, GROK_API, GROK_CLIENT_ID, GROK_DEVICE_URL, GROK_SCOPE, GROK_TOKEN_URL,
    GROK_VERSION,
};
pub use html::parse_callback_code_or_token;
pub use importers::{import_codex_from_cli, import_kiro_from_ide, import_opencode_from_cli};
pub use kiro::{kiro_headers, kiro_model_id, kiro_profile_arn};
pub use listener::spawn_callback_listener;
pub use manager::{OAuthManager, OAuthSession, PollGuard};
pub use opencode::{poll_opencode_device_flow, start_opencode_device_flow};
pub(crate) use subscription::claude_headers;
pub use subscription::{commandcode_headers, subscription_models_request, subscription_request};
pub use tokens::{complete_generic_token_flow, extract_jwt_claims, generate_pkce_challenge, generate_pkce_verifier};

// Crate-internal helpers shared by the provider modules via `crate::oauth::*`.
use device::post_form_json;
use html::{format_oauth_result_page, urlencoding_decode, urlencoding_encode};
use tokens::now_ms;

#[cfg(test)]
mod tests;
