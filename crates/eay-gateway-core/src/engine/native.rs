//! `/v1/messages` for Claude upstreams without translation: the client's body goes out as it came in and
//! the answer comes back as it is. The gateway still picks the account, fails over and records usage.

use super::delegation::ClientLeft;
use super::routing::cool_key;
use super::stream::{UsageGuard, UsageTap};
use super::tool_loop::gating::{latest_user_text, wants_media_tools};
use super::*;
use crate::providers::{find_provider_by_id, Target};
use crate::store::AccountRecord;
use crate::translate::{accepts_as_is, needs_thinking_binding, SseToOpenAi, CLAUDE_CODE_SYSTEM, THINKING_BINDING_BETA};
use reqwest::{RequestBuilder, Response};
use serde_json::value::{to_raw_value, RawValue};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::AtomicBool;

pub struct NativeRequest<'a> {
    /// The JSON body as the client sent it, and the same parsed.
    pub raw: &'a str,
    pub body: &'a Value,
    /// Requested model with its provider, e.g. `claude/claude-opus-5-6`, or `auto`.
    pub model: &'a str,
    /// The client's own `anthropic-beta` and `anthropic-version` headers.
    pub beta: Option<String>,
    pub version: Option<String>,
    /// `/v1/messages/count_tokens` instead of `/v1/messages`.
    pub count_tokens: bool,
}

/// An upstream answer to pass on, also when it is an error.
pub struct NativeReply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: ChatStream,
}

impl NativeRequest<'_> {
    /// Whether this target can take the body as it is.
    fn fits(&self, target: &Target) -> bool {
        let subscription = target.provider == "claude";
        let named = self.model.split_once('/').is_some_and(|(_, m)| m == target.model);
        (subscription || target.provider == "anthropic")
            && (named || accepts_as_is(self.body, &target.model))
            // Subscriptions only answer Claude Code; the translated path adds its prompt for others.
            && (!subscription || self.count_tokens || is_claude_code(&self.body["system"]))
    }

    /// The client's body for `model`. Everything else stays the text it was.
    fn body_for(&self, model: &str, bind_thinking: bool) -> serde_json::Result<String> {
        let mut fields: BTreeMap<String, &RawValue> = serde_json::from_str(self.raw)?;
        let model = to_raw_value(model)?;
        fields.insert("model".into(), &model);
        let mut thinking = self.body["thinking"].clone();
        if bind_thinking {
            crate::translate::bind_thinking(&mut thinking);
        }
        let thinking = to_raw_value(&thinking)?;
        if bind_thinking {
            fields.insert("thinking".into(), &thinking);
        }
        serde_json::to_string(&fields)
    }

    /// The request for one subscription login (`access_token`) or API key.
    fn build(&self, client: &Client, target: &Target, auth: Auth<'_>) -> serde_json::Result<RequestBuilder> {
        let path = if self.count_tokens { "messages/count_tokens" } else { "messages" };
        let bind = needs_thinking_binding(self.body);
        let mut betas: Vec<&str> = self.beta.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|b| !b.is_empty()).collect();
        let login = if matches!(auth, Auth::Login(_)) { &["claude-code-20250219", "oauth-2025-04-20"][..] } else { &[] };
        for beta in login.iter().copied().chain(bind.then_some(THINKING_BINDING_BETA)) {
            if !betas.contains(&beta) {
                betas.push(beta);
            }
        }
        let request = match auth {
            Auth::Login(token) => {
                crate::oauth::claude_headers(client.post(format!("https://api.anthropic.com/v1/{path}?beta=true")), token)
            }
            Auth::Key(key, base) => client.post(format!("{base}/{path}")).header("x-api-key", key),
        };
        let request = if betas.is_empty() { request } else { request.header("anthropic-beta", betas.join(",")) };
        Ok(request
            .header("anthropic-version", self.version.as_deref().unwrap_or("2023-06-01"))
            .header("Content-Type", "application/json")
            .header("Accept", if self.body["stream"] == true { "text/event-stream" } else { "application/json" })
            .body(self.body_for(&target.model, bind)?))
    }
}

enum Auth<'a> {
    Login(&'a str),
    Key(&'a str, &'a str),
}

/// How the prompt of `claude -p` and the Agent SDK starts, unless they extend Claude Code's own.
const AGENT_SDK_SYSTEM: &str = "You are a Claude agent, built on Anthropic's Claude Agent SDK.";

/// Claude Code puts a billing line in front of its prompt; the Agent SDK variant ends differently.
fn is_claude_code(system: &Value) -> bool {
    let known = |t: &str| t.starts_with(CLAUDE_CODE_SYSTEM.trim_end_matches('.')) || t.starts_with(AGENT_SDK_SYSTEM);
    match system {
        Value::String(s) => known(s),
        Value::Array(blocks) => {
            blocks.iter().filter_map(|b| b["text"].as_str()).find(|t| !t.starts_with("x-anthropic-billing-header:")).is_some_and(known)
        }
        _ => false,
    }
}

/// Names one attempt, so the translated path does not repeat it.
pub(super) fn attempt_id(target: &Target, acc: Option<&AccountRecord>) -> String {
    format!("{} {}", target.public(), cool_key(target, acc))
}

fn reply_headers(upstream: &Response) -> Vec<(&'static str, String)> {
    let header = |name: &'static str| Some((name, upstream.headers().get(name)?.to_str().ok()?.to_string()));
    ["content-type", "retry-after", "request-id"].into_iter().filter_map(header).collect()
}

fn whole(status: u16, headers: Vec<(&'static str, String)>, body: impl Into<Bytes>) -> NativeReply {
    let body = body.into();
    NativeReply { status, headers, body: futures::stream::once(async move { Ok(body) }).boxed() }
}

impl GatewayEngine {
    /// Answers a `/v1/messages` request natively, or returns None when it has to be translated:
    /// another provider is next in line, or a gateway feature changes the body. `opts` then says what
    /// was already tried.
    pub async fn native_messages(
        &self,
        key: Option<&VirtualKeyRecord>,
        req: &NativeRequest<'_>,
        opts: &mut ChatOptions,
    ) -> Result<Option<NativeReply>, ChatError> {
        if !req.count_tokens && changes_body(key, req, opts) {
            return Ok(None);
        }
        let run_id = opts.run_id.get_or_insert_with(|| format!("req_{}", uuid::Uuid::new_v4().simple())).clone();
        let mut client =
            ClientLeft { activity: self.activity.clone(), id: run_id.clone(), parent_id: None, agent: None, ended: req.count_tokens };
        let reply = self.try_native(key, req, opts, &run_id).await;
        client.ended = true;
        reply
    }

    async fn try_native(
        &self,
        key: Option<&VirtualKeyRecord>,
        req: &NativeRequest<'_>,
        opts: &mut ChatOptions,
        run_id: &str,
    ) -> Result<Option<NativeReply>, ChatError> {
        let (targets, settings, key_name) = self.check_key_and_resolve(key, req.model)?;
        // Before planning: that moves the round-robin cursor, and the translated path plans again.
        if !targets.iter().any(|t| req.fits(t)) {
            return if req.count_tokens { Err(no_claude(req.model)) } else { Ok(None) };
        }
        let phase = |phase: &str, message: String, target: Option<&str>| {
            if !req.count_tokens {
                self.activity.emit_phase(run_id, None, None, phase, message, target, None);
            }
        };
        let tags = UsageTags {
            source: opts.source.clone(),
            app: opts.app.clone(),
            saved_chars: opts.saved_chars.unwrap_or(0),
            ..Default::default()
        };
        let streaming = req.body["stream"] == true;
        let mut admitted = false;
        let mut tried: Vec<String> = Vec::new();
        let mut skipped: HashSet<String> = HashSet::new();
        let mut last_reply: Option<NativeReply> = None;
        let mut last_error = format!("no connected provider can serve '{}'", req.model);

        for (target, acc) in self.plan_attempts(&targets, &settings) {
            let cool = cool_key(&target, acc.as_ref());
            if !self.store.is_provider_enabled(&target.provider) || skipped.contains(&cool) {
                continue;
            }
            if !req.fits(&target) {
                if req.count_tokens {
                    continue;
                }
                opts.after_native = admitted.then_some(tried);
                return Ok(None);
            }
            if !admitted {
                self.admit_rate(key)?;
                admitted = true;
            }
            tried.push(attempt_id(&target, acc.as_ref()));
            let target_pub = target.public();
            phase("routing", format!("Routing to {target_pub}..."), Some(&target_pub));
            let t0 = std::time::Instant::now();
            let upstream = match self.send_native(req, &target, acc.as_ref()).await {
                Ok(Some(r)) => r,
                Ok(None) => continue,
                Err(e) => {
                    last_error = format!("{target_pub}: {e}");
                    last_reply = None;
                    skipped.insert(cool);
                    if let Some(a) = &acc {
                        let _ = self.store.record_account_error(&a.id, Some(&last_error));
                    }
                    phase("failover", format!("Failover from {last_error}"), Some(&target_pub));
                    if opts.no_failover {
                        break;
                    }
                    continue;
                }
            };
            let (status, headers) = (upstream.status(), reply_headers(&upstream));
            if !status.is_success() {
                let retry_after = upstream.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok());
                let text = upstream.text().await.unwrap_or_default();
                // Counting has its own limits, so it does not bench an account or show up as usage.
                if !req.count_tokens {
                    let cooldown = settings.cooldown_secs;
                    let failed = (status, retry_after, text.as_str());
                    last_error =
                        self.record_upstream_error(failed, &target, acc.as_ref(), &cool, key, &key_name, t0, streaming, cooldown, &tags);
                    tracing::warn!("[messages] {last_error}");
                    phase("failover", format!("Failover: {last_error}"), Some(&target_pub));
                }
                if self.store.cooling_until(&cool).is_some() || matches!(status.as_u16(), 401 | 402 | 403 | 429) {
                    skipped.insert(cool);
                }
                last_reply = Some(whole(status.as_u16(), headers, text));
                if opts.no_failover {
                    break;
                }
                continue;
            }
            if req.count_tokens {
                let bytes = upstream.bytes().await.map_err(|e| ChatError::BadGateway(e.to_string()))?;
                return Ok(Some(whole(status.as_u16(), headers, bytes)));
            }
            self.store.clear_cooldown(&cool);
            if let Some(a) = &acc {
                let _ = self.store.record_account_error(&a.id, None);
                self.sticky.lock().insert(target.provider.clone(), a.id.clone());
            }
            phase("waiting_upstream", format!("Streaming from {target_pub}..."), Some(&target_pub));
            let committed = Arc::new(AtomicBool::new(false));
            let guard = UsageGuard {
                store: self.store.clone(),
                tr: Arc::new(parking_lot::Mutex::new(SseToOpenAi::new("claude", target_pub.clone()))),
                activity: self.activity.clone(),
                run_id: run_id.to_string(),
                parent_id: None,
                agent: None,
                target: target_pub.clone(),
                key_id: key.map(|k| k.id.clone()),
                key_name: key_name.clone(),
                provider: target.provider.clone(),
                account_id: acc.as_ref().map(|a| a.id.clone()),
                model: target.model.clone(),
                tags: tags.clone(),
                t0,
                streaming,
                committed: committed.clone(),
            };
            let mut tap = UsageTap::new(guard, streaming);
            let mut chunks = upstream.bytes_stream();
            // Until the first byte arrives, another account can still answer.
            let first = match chunks.next().await {
                Some(Ok(bytes)) => bytes,
                broken => {
                    let reason = broken.and_then(Result::err).map_or_else(|| "empty answer".to_string(), |e| e.to_string());
                    last_error = format!("{target_pub}: {reason}");
                    last_reply = None;
                    phase("failover", format!("Failover from {last_error}"), Some(&target_pub));
                    if opts.no_failover {
                        break;
                    }
                    continue;
                }
            };
            committed.store(true, std::sync::atomic::Ordering::Relaxed);
            let body = futures::stream::once(async move { Ok(first) }).chain(chunks).map(move |chunk| {
                let bytes = chunk.map_err(std::io::Error::other)?;
                tap.push(&bytes);
                Ok(bytes)
            });
            return Ok(Some(NativeReply { status: status.as_u16(), headers, body: body.boxed() }));
        }
        phase("failed", format!("Failed: {last_error}"), None);
        last_reply.map(Some).ok_or_else(|| ChatError::BadGateway(format!("No connected AI provider could respond: {last_error}")))
    }

    /// None when the target has no usable login or key.
    async fn send_native(&self, req: &NativeRequest<'_>, target: &Target, acc: Option<&AccountRecord>) -> Result<Option<Response>, String> {
        let send = |auth: Auth<'_>| {
            let built = req.build(&self.http_client, target, auth).map_err(|e| e.to_string());
            async move { built?.send().await.map_err(|e| e.to_string()) }
        };
        if target.kind != "oauth" {
            let Some(provider) = find_provider_by_id(&target.provider) else { return Ok(None) };
            let Some((key, base)) = self.resolve_apikey_and_base(target, acc, provider) else { return Ok(None) };
            return send(Auth::Key(key.as_deref().unwrap_or_default(), &base)).await.map(Some);
        }
        let Some(acc) = acc else { return Ok(None) };
        // One forced refresh and retry when the login is rejected.
        for force in [false, true] {
            let cred = crate::oauth::fresh_credential(&self.http_client, &self.store, acc, force).await.map_err(|e| e.to_string())?;
            let token = cred["access_token"].as_str().unwrap_or_default();
            let upstream = send(Auth::Login(token)).await?;
            if force || upstream.status().as_u16() != 401 {
                return Ok(Some(upstream));
            }
        }
        Ok(None)
    }
}

fn no_claude(model: &str) -> ChatError {
    ChatError::NotFound(format!("Token counting needs a Claude subscription or Anthropic API key for '{model}'"))
}

/// Whether a gateway feature adds to the request or takes from it.
fn changes_body(key: Option<&VirtualKeyRecord>, req: &NativeRequest<'_>, opts: &ChatOptions) -> bool {
    let by_key =
        key.is_some_and(|k| k.project.is_some() || k.default_skills.as_ref().is_some_and(|s| !s.is_empty()) || !k.tool_policy.is_empty());
    let by_header = !opts.skills.is_empty()
        || !opts.mcp_servers.is_empty()
        || [&opts.session_id, &opts.team, &opts.project].iter().any(|o| o.is_some())
        || opts.max_context_chars > 0
        || opts.redact_secrets
        || opts.web_search
        || opts.deep_research;
    // A client with tools of its own keeps to those; a plain chat may ask the gateway for a picture.
    let no_tools = req.body["tools"].as_array().is_none_or(|t| t.is_empty());
    let wants_media = || no_tools && wants_media_tools(&latest_user_text(req.body), req.body);
    by_key || by_header || req.model.starts_with("agent/") || req.model.contains('+') || wants_media()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request<'a>(raw: &'a str, body: &'a Value, model: &'a str) -> NativeRequest<'a> {
        NativeRequest { raw, body, model, beta: Some("effort-2025-11-24, oauth-2025-04-20".into()), version: None, count_tokens: false }
    }

    fn target(provider: &str, model: &str) -> Target {
        Target { provider: provider.into(), model: model.into(), kind: if provider == "claude" { "oauth" } else { "apikey" }.into() }
    }

    #[test]
    fn a_login_replaces_the_clients_key_and_keeps_its_betas_and_body() {
        let raw = r#"{"model":"cc/claude-opus-5-6","zeta":{"b":1,"a":1.0},"tools":[{"type":"web_search_20260209","name":"web_search"}]}"#;
        let body: Value = serde_json::from_str(raw).unwrap();
        let req = request(raw, &body, "cc/claude-opus-5-6");
        let built = req.build(&Client::new(), &target("claude", "claude-opus-5-6"), Auth::Login("tok")).unwrap().build().unwrap();
        assert_eq!(built.url().as_str(), "https://api.anthropic.com/v1/messages?beta=true");
        assert_eq!(built.headers()["authorization"], "Bearer tok");
        assert_eq!(built.headers()["anthropic-beta"], "effort-2025-11-24,oauth-2025-04-20,claude-code-20250219");
        let sent = String::from_utf8(built.body().unwrap().as_bytes().unwrap().to_vec()).unwrap();
        assert!(sent.contains(r#"{"b":1,"a":1.0}"#), "nested values keep their text: {sent}");
        assert_eq!(serde_json::from_str::<Value>(&sent).unwrap()["model"], "claude-opus-5-6");
    }

    #[test]
    fn replayed_thinking_is_bound_unless_the_client_did_it() {
        let turn = json!([{ "role": "assistant", "content": [{ "type": "thinking", "thinking": "x", "signature": "s" }] }]);
        for (thinking, bound, beta) in [
            (json!({ "type": "adaptive" }), json!({ "prefix_mismatch_behavior": "drop_block" }), true),
            (json!({ "type": "adaptive", "block_binding": { "own": 1 } }), json!({ "own": 1 }), false),
        ] {
            let body = json!({ "model": "claude-opus-5-6", "thinking": thinking, "messages": turn });
            let raw = body.to_string();
            let built = request(&raw, &body, "anthropic/claude-opus-5-6");
            let built =
                built.build(&Client::new(), &target("anthropic", "claude-opus-5-6"), Auth::Key("k", "http://x")).unwrap().build().unwrap();
            let sent: Value = serde_json::from_slice(built.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(sent["thinking"]["block_binding"], bound);
            assert_eq!(built.headers()["anthropic-beta"].to_str().unwrap().contains(THINKING_BINDING_BETA), beta);
        }
    }

    #[test]
    fn a_subscription_takes_only_claude_codes_own_prompt() {
        let cases = [
            (json!([{ "text": CLAUDE_CODE_SYSTEM }]), true),
            (json!(format!("{CLAUDE_CODE_SYSTEM} More.")), true),
            (json!([{ "text": "x-anthropic-billing-header: cc_version=2;" }, { "text": CLAUDE_CODE_SYSTEM }]), true),
            (json!([{ "text": "You are Claude Code, Anthropic's official CLI for Claude, running within the Claude Agent SDK." }]), true),
            (json!([{ "text": "x-anthropic-billing-header: cc_version=2;" }, { "text": AGENT_SDK_SYSTEM }, { "text": "Hi." }]), true),
            (json!([{ "text": "Be brief." }, { "text": CLAUDE_CODE_SYSTEM }]), false),
            (json!([{ "text": "Be brief." }, { "text": AGENT_SDK_SYSTEM }]), false),
            (Value::Null, false),
        ];
        for (system, fits) in cases {
            let body = json!({ "system": system });
            let req = request("", &body, "claude/claude-opus-5-6");
            assert_eq!(req.fits(&target("claude", "claude-opus-5-6")), fits, "{body}");
            assert!(req.fits(&target("anthropic", "claude-opus-5-6")), "an API key takes any prompt");
            assert!(!req.fits(&target("codex", "claude-opus-5-6")));
        }
    }

    #[test]
    fn another_model_only_gets_a_body_it_understands() {
        let body = json!({ "thinking": { "type": "enabled", "budget_tokens": 2000 } });
        let req = request("", &body, "auto");
        assert!(!req.fits(&target("anthropic", "claude-opus-5-6")), "needs adaptive thinking");
        assert!(req.fits(&target("anthropic", "claude-haiku-4-5")));
        assert!(request("", &body, "an/claude-opus-5-6").fits(&target("anthropic", "claude-opus-5-6")), "the client chose it");
    }
}
