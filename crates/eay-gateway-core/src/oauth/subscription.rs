//! Upstream chat / model-list request builders for subscription accounts.

use super::codebuddy::codebuddy;
use super::kiro::KIRO_REGION;
use super::minimax::minimax_hosts;
use super::zai::ZAI_API;
use super::*;
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// The Codex CLI the gateway presents itself as. The backend offers a model only from its minimum CLI version
/// on (0.177.0 for `gpt-6.3-astra`).
/// shortcut: pinned; bump it when a new Codex model is missing from the synced list.
pub const CODEX_CLI_VERSION: &str = "0.180.0";
pub const CLAUDE_USER_AGENT: &str = "claude-cli/2.1.280 (external, sdk-cli)";

/// Builds the upstream streaming request for one subscription account.
/// Returns the request plus the stream format: "codex", "claude", "gemini", or "openai" (pass-through).
pub fn subscription_request(
    client: &Client,
    provider: &str,
    cred: &Value,
    model: &str,
    body: &Value,
) -> Option<(reqwest::RequestBuilder, &'static str)> {
    let tok = cred["access_token"].as_str().unwrap_or("");
    let mut openai_body = body.clone();
    crate::translate::strip_gateway_fields(&mut openai_body);
    crate::translate::strip_unsupported_reasoning(&mut openai_body, model);
    openai_body["model"] = json!(model);
    openai_body["stream"] = json!(true);
    let openai = |url: &str, bearer: &str| client.post(url).bearer_auth(bearer).header("Accept", "text/event-stream").json(&openai_body);
    Some(match provider {
        "codex" => {
            let mut r = client
                .post("https://chatgpt.com/backend-api/codex/responses")
                .bearer_auth(tok)
                .header("Accept", "text/event-stream")
                .header("originator", "codex_cli_rs")
                .header("User-Agent", format!("codex_cli_rs/{CODEX_CLI_VERSION}"))
                .json(&crate::translate::openai_to_codex(body, model));
            if let Some(aid) = cred["account_id"].as_str() {
                r = r.header("chatgpt-account-id", aid);
            }
            (r, "codex")
        }
        "claude" => {
            let mut b = crate::translate::openai_to_claude_oauth(body, model);
            let mut beta = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14".to_string();
            if crate::translate::drop_stale_thinking(&mut b) {
                beta = format!("{beta},{}", crate::translate::THINKING_BINDING_BETA);
            }
            (
                claude_headers(client.post("https://api.anthropic.com/v1/messages?beta=true"), tok)
                    .header("anthropic-version", "2023-06-01")
                    .header("anthropic-beta", beta)
                    .header("Accept", "text/event-stream")
                    .json(&b),
                "claude",
            )
        }
        "gemini-cli" => {
            let mut b = crate::translate::openai_to_gemini(body, model, cred["project_id"].as_str());
            // Google's documented value for function calls that come without their signature.
            crate::translate::sign_function_calls(&mut b, "skip_thought_signature_validator");
            (
                client
                    .post("https://cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse")
                    .bearer_auth(tok)
                    .header("User-Agent", format!("GeminiCLI/0.34.0/{model} (darwin; arm64)"))
                    .header("X-Goog-Api-Client", "google-genai-sdk/1.41.0 gl-node/v22.19.0")
                    .header("Accept", "text/event-stream")
                    .json(&b),
                "gemini",
            )
        }
        "kiro" => {
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let seed = msgs.iter().find(|m| m["role"] == "user").map(|m| m["content"].to_string()).unwrap_or_default();
            let h = hex::encode(Sha256::digest(seed.as_bytes()));
            let conv = format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]);
            let b = crate::kiro::openai_to_kiro(body, &kiro_model_id(model), &conv, kiro_profile_arn(cred));
            let region = cred["region"].as_str().unwrap_or(KIRO_REGION);
            (kiro_headers(client.post(format!("https://q.{region}.amazonaws.com/generateAssistantResponse")), cred).json(&b), "kiro")
        }
        "grok-cli" => {
            let (upstream, effort) = grok_model_and_effort(model);
            let mut b = crate::translate::openai_to_codex(body, &upstream);
            if let Some(e) = effort {
                b["reasoning"] = json!({ "effort": e, "summary": "concise" });
                b["include"] = json!(["reasoning.encrypted_content"]);
            }
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let turns = msgs.iter().filter(|m| m["role"] == "user").count();
            let seed = msgs.iter().find(|m| m["role"] == "user").map(|m| m["content"].to_string()).unwrap_or_default();
            let h = hex::encode(Sha256::digest(seed.as_bytes()));
            let conv = format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]);
            (
                grok_headers(client.post(format!("{GROK_API}/responses")), cred, &conv, turns, &upstream)
                    .header("Accept", "text/event-stream")
                    .json(&b),
                "codex",
            )
        }
        "antigravity" => {
            let upstream = ag_upstream_model(model);
            let mut b = crate::translate::openai_to_gemini(body, &upstream, cred["project_id"].as_str());
            crate::translate::antigravity_envelope(&mut b, AG_DEFAULT_THOUGHT_SIGNATURE);
            (
                client
                    .post(format!("{AG_CHAT_BASE}/v1internal:streamGenerateContent?alt=sse"))
                    .bearer_auth(tok)
                    .header("User-Agent", AG_USER_AGENT)
                    .header("Accept", "text/event-stream")
                    .json(&b),
                "gemini",
            )
        }
        "copilot" => (
            openai("https://api.githubcopilot.com/chat/completions", cred["copilot_token"].as_str().unwrap_or(""))
                .header("copilot-integration-id", "vscode-chat")
                .header("editor-version", "vscode/1.110.0")
                .header("editor-plugin-version", "copilot-chat/0.38.0")
                .header("user-agent", "GitHubCopilotChat/0.38.0")
                .header("openai-intent", "conversation-panel")
                .header("x-github-api-version", "2025-04-01")
                .header("X-Initiator", "user"),
            "openai",
        ),
        "kimi" => {
            let mut r = openai("https://api.kimi.com/coding/v1/chat/completions", tok);
            for (k, v) in kimi_headers(cred["device_id"].as_str().unwrap_or("")) {
                r = r.header(k, v);
            }
            (r, "openai")
        }
        "kilocode" => {
            let mut r = openai("https://api.kilo.ai/api/openrouter/chat/completions", tok);
            if let Some(org) = cred["org_id"].as_str() {
                r = r.header("X-Kilocode-OrganizationID", org);
            }
            (r, "openai")
        }
        "muse" => (openai("https://api.meta.ai/v1/chat/completions", tok), "openai"),
        "cline" => (
            client
                .post(format!("{CLINE_API}/chat/completions"))
                .bearer_auth(cline_bearer(tok))
                .header("Accept", "text/event-stream")
                .header("HTTP-Referer", "https://cline.bot")
                .header("X-Title", "Cline")
                .header("X-CLIENT-TYPE", "eay-gateway")
                .header("X-PLATFORM", std::env::consts::OS)
                .json(&openai_body),
            "openai",
        ),
        "minimax-code" | "minimax-code-global" => {
            let (_, agent) = minimax_hosts(provider);
            let mut b = crate::translate::openai_to_anthropic(body, model);
            b["stream"] = json!(true);
            let tz = chrono::Local::now().offset().local_minus_utc() / 60;
            (
                client
                    .post(format!("{agent}/mavis/api/v1/llm/v1/messages"))
                    .bearer_auth(tok)
                    .header("anthropic-version", "2023-06-01")
                    .header("Accept", "text/event-stream")
                    .header("User-Agent", "MiniMaxAgent")
                    .header("X-Mavis-Agent-Id", "main")
                    .header("x-api-key", "sk-xxx") // placeholder the endpoint expects; auth is the bearer token
                    .header("X-Mavis-Timezone-Offset", tz.to_string())
                    .header("X-Mavis-Session-Id", Uuid::new_v4().to_string())
                    .json(&b),
                "claude",
            )
        }
        "zed" => zed::chat_request(client, cred, model, body),
        "trae" => trae::chat_request(client, cred, model, body),
        "opencode" => opencode::chat_request(client, cred, &openai_body),
        "codebuddy-cn" | "codebuddy-intl" => {
            let cb = codebuddy(provider);
            // CodeBuddy's channel check rejects requests without the plugin's conversation ids.
            let rid = Uuid::new_v4().to_string();
            (
                openai(&format!("https://{}/v2/chat/completions", cb.host), tok)
                    .header("User-Agent", cb.chat_ua)
                    .header("X-Product", "SaaS")
                    .header("X-IDE-Type", cb.ide)
                    .header("X-IDE-Name", cb.ide)
                    .header("x-requested-with", "XMLHttpRequest")
                    .header("x-codebuddy-request", "1")
                    .header("X-Request-ID", &rid)
                    .header("X-Conversation-ID", Uuid::new_v4().to_string())
                    .header("X-Conversation-Request-ID", &rid)
                    .header("X-Conversation-Message-ID", &rid),
                "openai",
            )
        }
        "glm-coding" => {
            let mut b = crate::translate::openai_to_anthropic(body, model);
            b["stream"] = json!(true);
            (
                client
                    .post(format!("{ZAI_API}/api/anthropic/v1/messages?beta=true"))
                    .header("x-api-key", tok)
                    .header("anthropic-version", "2023-06-01")
                    .header("anthropic-beta", "claude-code-20250219,interleaved-thinking-2025-05-14")
                    .header("Accept", "text/event-stream")
                    .json(&b),
                "claude",
            )
        }
        "nous" => {
            // Nous requires attribution tags on its inference API.
            openai_body["tags"] = json!(["product=beacon", "client=beacon"]);
            let key = cred["api_key"].as_str().unwrap_or(tok);
            (
                client
                    .post("https://inference-api.nousresearch.com/v1/chat/completions")
                    .bearer_auth(key)
                    .header("Accept", "text/event-stream")
                    .json(&openai_body),
                "openai",
            )
        }
        _ => return None,
    })
}

/// What a Claude subscription login needs on every inference request, besides its betas.
pub(crate) fn claude_headers(r: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    r.bearer_auth(token)
        .header("anthropic-dangerous-direct-browser-access", "true")
        .header("x-app", "cli")
        .header("User-Agent", CLAUDE_USER_AGENT)
}

/// Command Code only serves clients that look like its CLI.
/// shortcut: CLI version is pinned; bump it if Command Code starts rejecting old clients.
pub fn commandcode_headers(r: reqwest::RequestBuilder, key: &str, session: &str) -> reqwest::RequestBuilder {
    r.bearer_auth(key)
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .header("User-Agent", "cli")
        .header("x-command-code-version", "1.88.5")
        .header("x-cli-environment", "production")
        .header("x-cli-surface", "cli")
        .header("x-taste-learning", "false")
        .header("x-project-slug", "eay-gateway")
        .header("x-session-id", session)
}

/// Request for a subscription provider's model list, for providers that expose one.
pub fn subscription_models_request(client: &Client, provider: &str, cred: &Value) -> Option<reqwest::RequestBuilder> {
    let tok = cred["access_token"].as_str().unwrap_or("");
    Some(match provider {
        "copilot" => client
            .get("https://api.githubcopilot.com/models")
            .bearer_auth(cred["copilot_token"].as_str().unwrap_or(""))
            .header("copilot-integration-id", "vscode-chat")
            .header("editor-version", "vscode/1.110.0")
            .header("editor-plugin-version", "copilot-chat/0.38.0")
            .header("user-agent", "GitHubCopilotChat/0.38.0"),
        "kimi" => {
            let mut r = client.get("https://api.kimi.com/coding/v1/models").bearer_auth(tok);
            for (k, v) in kimi_headers(cred["device_id"].as_str().unwrap_or("")) {
                r = r.header(k, v);
            }
            r
        }
        "kilocode" => client.get("https://api.kilo.ai/api/openrouter/models").bearer_auth(tok),
        "cline" => client.get(format!("{CLINE_API}/models")).bearer_auth(cline_bearer(tok)),
        "grok-cli" => grok_headers(client.get(format!("{GROK_API}/models")), cred, "models", 0, ""),
        // Returns {models: {<id>: {displayName, isInternal, quotaInfo}}}; ids are Antigravity's own.
        "antigravity" => client
            .post(format!("{AG_CHAT_BASE}/v1internal:fetchAvailableModels"))
            .bearer_auth(tok)
            .header("User-Agent", AG_USER_AGENT)
            .json(&json!({ "project": cred["project_id"] })),
        "zed" => zed::models_request(client, cred),
        "opencode" => opencode::models_request(client, cred),
        "nous" => client.get("https://inference-api.nousresearch.com/v1/models").bearer_auth(cred["api_key"].as_str().unwrap_or(tok)),
        "claude" => client
            .get("https://api.anthropic.com/v1/models?limit=1000")
            .bearer_auth(tok)
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("User-Agent", CLAUDE_USER_AGENT),
        "codex" => {
            let r = client
                .get(format!("https://chatgpt.com/backend-api/codex/models?client_version={CODEX_CLI_VERSION}"))
                .bearer_auth(tok)
                .header("originator", "codex_cli_rs")
                .header("User-Agent", format!("codex_cli_rs/{CODEX_CLI_VERSION}"));
            match cred["account_id"].as_str() {
                Some(aid) => r.header("chatgpt-account-id", aid),
                None => r,
            }
        }
        // Gemini CLI has no list either, but its quota names every model the account may use.
        "gemini-cli" => client
            .post("https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota")
            .bearer_auth(tok)
            .json(&json!({ "project": cred["project_id"].as_str()? })),
        // Muse has no model list for subscription tokens.
        _ => return None,
    })
}
