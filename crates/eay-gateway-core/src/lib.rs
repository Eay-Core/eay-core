//! The engine behind eay-gateway: provider catalog, account and key storage, OAuth logins,
//! request routing with fallback, wire-format translators, live quotas and model lists.
//! The HTTP server lives in the `eay-gateway` crate; embed this crate to run routing in-process.

pub mod cipher;
pub mod connect;
pub mod control;
pub mod cortex;
pub mod engine;
pub mod github;
pub mod kiro;
pub mod local_usage;
pub mod mcp;
pub mod mcp_oauth;
pub mod media;
pub mod media_tools;
pub mod models;
pub mod oauth;
pub mod pricing;
pub mod providers;
pub mod quota;
pub mod search;
pub mod skills;
pub mod store;
pub mod telegram_account;
pub mod token_saver;
pub mod translate;
pub mod workspace;

pub use cipher::Cipher;
pub use engine::{ChatError, ChatReply, ChatStream, GatewayEngine};
pub use providers::{OAuthProviderMeta, Provider, Target, OAUTH_PROVIDERS, PROVIDERS};
pub use store::{AccountRecord, GatewaySettings, GatewayStore, ProviderRecord, VirtualKeyRecord};
