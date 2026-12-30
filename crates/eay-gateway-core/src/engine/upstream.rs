use super::routing::{blocked_reason, cool_key, cooldown_for, BLOCKED_SECS};
use super::*;
use crate::providers::{find_provider_by_id, Provider, Target};
use crate::store::{AccountRecord, GatewaySettings, UsageEntry, VirtualKeyRecord};
use crate::translate::{openai_to_anthropic, openai_to_commandcode};
use serde_json::{json, Value};

impl GatewayEngine {
    /// The request's own choice, otherwise the gateway setting.
    pub fn token_saver_on(&self, opts: &ChatOptions) -> bool {
        opts.token_saver.unwrap_or_else(|| self.store.get_setting("token_saver").as_deref() == Some("true"))
    }

    pub(super) fn check_key_and_resolve(
        &self,
        key: Option<&VirtualKeyRecord>,
        req_model: &str,
    ) -> Result<(Vec<Target>, GatewaySettings, String), ChatError> {
        let key_name = key.map(|k| k.name.clone()).unwrap_or_else(|| "AI Copilot".to_string());
        if let Some(k) = key {
            if let Some(tok_limit) = k.max_tokens_budget.filter(|l| *l > 0) {
                if (k.total_input_tokens + k.total_output_tokens) >= tok_limit {
                    return Err(ChatError::RateLimited(format!("Token budget of {tok_limit} reached for key '{}'", k.name)));
                }
            }
            if let Some(cost_limit) = k.max_cost_usd.filter(|l| *l > 0.0) {
                if self.store.key_total_cost(&k.id) >= cost_limit {
                    return Err(ChatError::RateLimited(format!("Cost budget of ${cost_limit:.4} reached for key '{}'", k.name)));
                }
            }
        }
        let mut targets = self.resolve_targets(req_model);
        if let Some(allowed) = key.and_then(|k| k.allowed_providers.clone()).filter(|a| !a.is_empty()) {
            // Entries may be provider ids ("codex") or aliases ("cx").
            targets.retain(|t| allowed.iter().any(|a| *a == t.provider || t.public().starts_with(&format!("{a}/"))));
            if targets.is_empty() {
                return Err(ChatError::Forbidden(format!("Key '{}' is not allowed to use {req_model}", key_name)));
            }
        }
        Ok((targets, self.store.get_gateway_settings(), key_name))
    }

    pub(super) fn resolve_apikey_and_base(
        &self,
        target: &Target,
        acc: Option<&AccountRecord>,
        p: &Provider,
    ) -> Option<(Option<String>, String)> {
        let rec = self.store.get_provider_record(&target.provider);
        if rec.as_ref().map(|r| !r.enabled).unwrap_or(false) {
            return None;
        }
        // An extra key (stored as an account) overrides the provider's main key.
        let api_key = match acc {
            Some(a) => a.cred["api_key"].as_str().map(String::from),
            None => self.store.get_provider_key(&target.provider),
        };
        if p.needs_key && api_key.is_none() {
            return None;
        }
        let base = rec.and_then(|r| r.base_url).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| p.base_url.to_string());
        Some((api_key, base.trim_end_matches('/').to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_upstream_error(
        &self,
        upstream: reqwest::Response,
        target: &Target,
        acc: Option<&AccountRecord>,
        cool: &str,
        key: Option<&VirtualKeyRecord>,
        key_name: &str,
        t0: std::time::Instant,
        streaming: bool,
        cooldown_secs: u64,
        tags: &UsageTags,
    ) -> String {
        let status = upstream.status();
        let retry_after = upstream.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok());
        let err_text = upstream.text().await.unwrap_or_default();
        let failed = (status, retry_after, err_text.as_str());
        self.record_upstream_error(failed, target, acc, cool, key, key_name, t0, streaming, cooldown_secs, tags)
    }

    /// Logs a failed attempt (status, `retry-after`, body), benches the upstream if it is out of quota,
    /// and returns the message for the caller.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_upstream_error(
        &self,
        (status, retry_after, err_text): (reqwest::StatusCode, Option<u64>, &str),
        target: &Target,
        acc: Option<&AccountRecord>,
        cool: &str,
        key: Option<&VirtualKeyRecord>,
        key_name: &str,
        t0: std::time::Instant,
        streaming: bool,
        cooldown_secs: u64,
        tags: &UsageTags,
    ) -> String {
        self.store.record_usage(&UsageEntry {
            key_id: key.map(|k| k.id.as_str()),
            key_name: Some(key_name),
            provider: Some(&target.provider),
            account_id: acc.map(|a| a.id.as_str()),
            model: Some(&target.model),
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            cache_write_tokens: (0, 0),
            duration_ms: t0.elapsed().as_millis() as i64,
            status: "error",
            status_code: i64::from(status.as_u16()),
            error: Some(err_text),
            streaming,
            agent: tags.agent.as_deref(),
            team: tags.team.as_deref(),
            project: tags.project.as_deref(),
            source: tags.source.as_deref(),
            app: tags.app.as_deref(),
            cortex: tags.cortex,
            run: tags.run.as_deref(),
            saved_chars: tags.saved_chars,
        });
        let mut msg = format!("{} HTTP {}: {}", target.public(), status, err_text.chars().take(300).collect::<String>());
        if let Some(reason) = blocked_reason(status.as_u16(), err_text) {
            self.store.block(cool, BLOCKED_SECS, &reason);
            msg.push_str(" (account blocked by the provider, tried last from now on)");
        } else if let Some(secs) = cooldown_for(status.as_u16(), retry_after, err_text, cooldown_secs) {
            self.store.cool_down(cool, secs);
            msg.push_str(&format!(" (cooling {secs}s)"));
        }
        if let Some(a) = acc {
            let _ = self.store.record_account_error(&a.id, Some(&msg));
        }
        msg
    }

    pub(super) fn build_apikey_chat_request(
        &self,
        p: &Provider,
        base: &str,
        key: Option<String>,
        target: &Target,
        body: &Value,
    ) -> (reqwest::RequestBuilder, &'static str) {
        if p.family == "commandcode" {
            // Same conversation -> same thread, keyed on the first user message.
            let seed = body["messages"]
                .as_array()
                .and_then(|m| m.iter().find(|m| m["role"] == "user"))
                .map(|m| m["content"].to_string())
                .unwrap_or_default();
            let thread = commandcode_thread_id(&seed);
            let r = crate::oauth::commandcode_headers(
                self.http_client.post(format!("{base}/alpha/generate")),
                key.as_deref().unwrap_or(""),
                &thread,
            )
            .json(&openai_to_commandcode(body, &target.model, &thread));
            (r, "commandcode")
        } else if p.family == "openai-responses" {
            // Same wire format as Codex, minus the ChatGPT-specific fields.
            let mut b = crate::translate::openai_to_codex(body, &target.model);
            if let Some(o) = b.as_object_mut() {
                o.remove("store");
                o.remove("include");
            }
            let r = self.http_client.post(format!("{base}/responses")).bearer_auth(key.unwrap_or_default()).json(&b);
            (r, "codex")
        } else if p.family == "anthropic" {
            let mut b = openai_to_anthropic(body, &target.model);
            b["stream"] = json!(true);
            let mut r = self
                .http_client
                .post(format!("{base}/messages"))
                .header("x-api-key", key.unwrap_or_default())
                .header("anthropic-version", "2023-06-01");
            if p.id == "anthropic" && crate::translate::drop_stale_thinking(&mut b) {
                r = r.header("anthropic-beta", crate::translate::THINKING_BINDING_BETA);
            }
            let r = r.json(&b);
            (r, "claude")
        } else {
            let mut b = body.clone();
            crate::translate::strip_gateway_fields(&mut b);
            crate::translate::strip_unsupported_reasoning(&mut b, &target.model);
            b["model"] = json!(target.model);
            b["stream"] = json!(true);
            b["stream_options"] = json!({ "include_usage": true });
            let mut r = self.http_client.post(format!("{base}/chat/completions")).json(&b);
            if let Some(k) = key {
                // Azure's v1 API takes the key in `api-key`, not a bearer token.
                r = if p.id == "azure-openai" { r.header("api-key", k) } else { r.bearer_auth(k) };
            }
            (r, "openai")
        }
    }

    /// Forwards an OpenAI-compatible endpoint (`/images/generations`, `/audio/speech`, `/audio/transcriptions`)
    /// to connected OpenAI-family API-key providers with failover and cooldowns. Only `source` and
    /// `app` of `opts` apply here.
    pub async fn passthrough_openai_post(
        &self,
        key: Option<VirtualKeyRecord>,
        path: &str,
        req_model: &str,
        payload: PassthroughPayload,
        opts: &ChatOptions,
    ) -> Result<PassthroughReply, ChatError> {
        self.admit_rate(key.as_ref())?;
        let (targets, settings, key_name) = self.check_key_and_resolve(key.as_ref(), req_model)?;
        let mut last_error = format!("no connected OpenAI-compatible provider can serve '{req_model}'");
        // Embeddings, images and audio count toward the key's project too.
        let passthrough_tags = UsageTags {
            project: key.as_ref().and_then(|k| k.project.clone()),
            source: opts.source.clone(),
            app: opts.app.clone(),
            ..Default::default()
        };

        for (target, acc) in self.plan_attempts(&targets, &settings) {
            if target.kind != "apikey" || !self.store.is_provider_enabled(&target.provider) {
                continue;
            }
            let Some(p) = find_provider_by_id(&target.provider) else { continue };
            if p.family != crate::providers::OPENAI && p.family != crate::providers::MEDIA {
                continue;
            }
            let Some((api_key, base)) = self.resolve_apikey_and_base(&target, acc.as_ref(), p) else {
                continue;
            };

            let cool = cool_key(&target, acc.as_ref());
            let t0 = std::time::Instant::now();
            if crate::media::is_native(p.id) {
                let k = api_key.unwrap_or_default();
                match crate::media::call(&self.http_client, p.id, path, &k, &base, &target.model, &payload).await {
                    Ok((content_type, body)) => {
                        self.store.clear_cooldown(&cool);
                        self.store.record_usage(&UsageEntry {
                            key_id: key.as_ref().map(|k| k.id.as_str()),
                            key_name: Some(&key_name),
                            provider: Some(&target.provider),
                            account_id: acc.as_ref().map(|a| a.id.as_str()),
                            model: Some(&target.model),
                            input_tokens: 0,
                            output_tokens: 0,
                            cached_tokens: 0,
                            cache_write_tokens: (0, 0),
                            duration_ms: t0.elapsed().as_millis() as i64,
                            status: "ok",
                            status_code: 200,
                            error: None,
                            streaming: false,
                            agent: None,
                            team: None,
                            project: passthrough_tags.project.as_deref(),
                            source: passthrough_tags.source.as_deref(),
                            app: passthrough_tags.app.as_deref(),
                            cortex: None,
                            run: None,
                            saved_chars: 0,
                        });
                        return Ok(PassthroughReply { status: 200, content_type, body });
                    }
                    Err(e) => {
                        last_error = format!("{}: {e}", target.public());
                        continue;
                    }
                }
            }
            let mut req = self.http_client.post(format!("{base}/{path}"));
            if let Some(k) = api_key {
                req = if p.id == "azure-openai" { req.header("api-key", k) } else { req.bearer_auth(k) };
            }
            req = match &payload {
                PassthroughPayload::Json(v) => {
                    let mut b = v.clone();
                    b["model"] = json!(target.model);
                    req.json(&b)
                }
                PassthroughPayload::Raw { content_type, body } => req.header("content-type", content_type).body(body.clone()),
            };

            let upstream = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    last_error = format!("{}: {e}", target.public());
                    continue;
                }
            };
            let status = upstream.status();
            if !status.is_success() {
                last_error = self
                    .handle_upstream_error(
                        upstream,
                        &target,
                        acc.as_ref(),
                        &cool,
                        key.as_ref(),
                        &key_name,
                        t0,
                        false,
                        settings.cooldown_secs,
                        &passthrough_tags,
                    )
                    .await;
                continue;
            }
            self.store.clear_cooldown(&cool);
            if let Some(a) = &acc {
                let _ = self.store.record_account_error(&a.id, None);
                self.sticky.lock().insert(target.provider.clone(), a.id.clone());
            }
            let content_type =
                upstream.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/json").to_string();
            let resp_bytes = upstream.bytes().await.map_err(|e| ChatError::BadGateway(e.to_string()))?;
            self.store.record_usage(&UsageEntry {
                key_id: key.as_ref().map(|k| k.id.as_str()),
                key_name: Some(&key_name),
                provider: Some(&target.provider),
                account_id: acc.as_ref().map(|a| a.id.as_str()),
                model: Some(&target.model),
                input_tokens: 0,
                output_tokens: 0,
                cached_tokens: 0,
                cache_write_tokens: (0, 0),
                duration_ms: t0.elapsed().as_millis() as i64,
                status: "ok",
                status_code: i64::from(status.as_u16()),
                error: None,
                streaming: false,
                agent: None,
                team: None,
                project: passthrough_tags.project.as_deref(),
                source: passthrough_tags.source.as_deref(),
                app: passthrough_tags.app.as_deref(),
                cortex: None,
                run: None,
                saved_chars: 0,
            });
            return Ok(PassthroughReply { status: status.as_u16(), content_type, body: resp_bytes });
        }

        Err(ChatError::BadGateway(format!("No connected AI provider could respond: {last_error}")))
    }
}
