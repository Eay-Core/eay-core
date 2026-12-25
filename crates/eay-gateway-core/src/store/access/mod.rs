use super::{hash_key, now, query_rows, GatewaySettings, GatewayStore, VirtualKeyRecord, KEY_PREFIX};
use rusqlite::params;
use std::collections::HashMap;
use uuid::Uuid;

mod mcp_servers;
mod profiles;
mod sessions;

impl GatewayStore {
    // ---- Combos -----------------------------------------------------
    pub fn list_combos(&self) -> HashMap<String, Vec<String>> {
        let conn = self.conn.lock();
        query_rows(&conn, "SELECT name, targets FROM combos", [], |row| {
            let name: String = row.get(0)?;
            let targets_json: String = row.get(1)?;
            let targets: Vec<String> = serde_json::from_str(&targets_json).unwrap_or_default();
            Ok((name, targets))
        })
        .into_iter()
        .collect()
    }

    pub fn save_combo(&self, name: &str, targets: &[String]) -> Result<(), String> {
        let targets_json = serde_json::to_string(targets).map_err(|e| e.to_string())?;
        let conn = self.conn.lock();
        conn.execute("INSERT OR REPLACE INTO combos (name, targets) VALUES (?1, ?2)", params![name, targets_json])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_combo(&self, name: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        let count = conn.execute("DELETE FROM combos WHERE name = ?1", params![name]).map_err(|e| e.to_string())?;
        Ok(count > 0)
    }

    // ---- Virtual Keys ----------------------------------------------
    pub fn list_virtual_keys(&self) -> Vec<VirtualKeyRecord> {
        let conn = self.conn.lock();
        query_rows(
            &conn,
            "SELECT id, name, key_prefix, enabled, allowed_providers, rate_limit_per_min, created_at, last_used_at, total_requests, total_input_tokens, total_output_tokens, default_skills, max_tokens_budget, max_cost_usd, max_concurrent, tool_policy, project FROM keys ORDER BY created_at DESC",
            [],
            |r| {
                let allowed_providers_json: Option<String> = r.get(4)?;
                let allowed_providers = allowed_providers_json.and_then(|j| serde_json::from_str(&j).ok());
                let default_skills_json: Option<String> = r.get(11)?;
                let default_skills = default_skills_json.and_then(|j| serde_json::from_str(&j).ok());
                Ok(VirtualKeyRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    key_prefix: r.get(2)?,
                    enabled: r.get::<_, i64>(3)? != 0,
                    allowed_providers,
                    rate_limit_per_min: r.get(5)?,
                    max_tokens_budget: r.get(12)?,
                    max_cost_usd: r.get(13)?,
                    default_skills,
                    max_concurrent: r.get(14)?,
                    tool_policy: r.get::<_, Option<String>>(15)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
                    project: r.get(16)?,
                    created_at: r.get(6)?,
                    last_used_at: r.get(7)?,
                    total_requests: r.get(8)?,
                    total_input_tokens: r.get(9)?,
                    total_output_tokens: r.get(10)?,
                })
            },
        )
    }

    pub fn create_virtual_key(
        &self,
        name: &str,
        allowed_providers: Option<Vec<String>>,
        rate_limit_per_min: Option<i64>,
    ) -> Result<(VirtualKeyRecord, String), String> {
        let id = Uuid::new_v4().to_string();
        let random_hex: String = (0..32).map(|_| format!("{:x}", rand::random::<u8>() % 16)).collect();
        let secret = format!("{}{}", KEY_PREFIX, random_hex);
        let key_hash = hash_key(&secret);
        let key_prefix = format!("{}...", &secret[..std::cmp::min(12, secret.len())]);
        let created_at = now();
        let allowed_json = allowed_providers.as_ref().and_then(|p| serde_json::to_string(p).ok());

        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO keys (id, name, key_hash, key_prefix, enabled, allowed_providers, rate_limit_per_min, created_at)
            VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7)
            "#,
            params![id, name, key_hash, key_prefix, allowed_json, rate_limit_per_min, created_at],
        )
        .map_err(|e| e.to_string())?;

        let record = VirtualKeyRecord {
            id,
            name: name.to_string(),
            key_prefix,
            enabled: true,
            allowed_providers,
            rate_limit_per_min,
            max_tokens_budget: None,
            max_cost_usd: None,
            default_skills: None,
            max_concurrent: None,
            tool_policy: Default::default(),
            project: None,
            created_at,
            last_used_at: None,
            total_requests: 0,
            total_input_tokens: 0,
            total_output_tokens: 0,
        };
        Ok((record, secret))
    }

    /// Records one admission under `rate_limit_per_min` for the last 60s window.
    /// Returns `false` when the key is already at the limit. Hits persist across restarts.
    pub fn admit_rate_limit(&self, key_id: &str, limit: i64) -> bool {
        if limit <= 0 {
            return true;
        }
        let now = now();
        let since = now - 60.0;
        let conn = self.conn.lock();
        let _ = conn.execute("DELETE FROM key_rate_hits WHERE ts < ?1", params![since]);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM key_rate_hits WHERE key_id = ?1 AND ts >= ?2", params![key_id, since], |r| r.get(0))
            .unwrap_or(0);
        if count >= limit {
            return false;
        }
        if conn.execute("INSERT INTO key_rate_hits (key_id, ts) VALUES (?1, ?2)", params![key_id, now]).is_err() {
            tracing::warn!("[gateway db] failed to record rate hit for key {key_id}");
            return false;
        }
        true
    }

    pub fn set_virtual_key_limits(&self, id: &str, max_tokens_budget: Option<i64>, max_cost_usd: Option<f64>) -> Result<(), String> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE keys SET max_tokens_budget = ?1, max_cost_usd = ?2 WHERE id = ?3",
            params![max_tokens_budget, max_cost_usd, id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_virtual_key_tool_policy(&self, id: &str, policy: &crate::mcp::ToolPolicy) -> Result<(), String> {
        policy.validate()?;
        let json = if policy.is_empty() { None } else { Some(serde_json::to_string(policy).map_err(|e| e.to_string())?) };
        let conn = self.conn.lock();
        conn.execute("UPDATE keys SET tool_policy = ?1 WHERE id = ?2", params![json, id]).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_virtual_key_concurrency(&self, id: &str, max_concurrent: Option<i64>) -> Result<(), String> {
        let conn = self.conn.lock();
        conn.execute("UPDATE keys SET max_concurrent = ?1 WHERE id = ?2", params![max_concurrent.filter(|n| *n > 0), id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn key_total_cost(&self, id: &str) -> f64 {
        let conn = self.conn.lock();
        conn.query_row("SELECT COALESCE(SUM(cost), 0.0) FROM usage WHERE key_id = ?1", params![id], |r| r.get(0)).unwrap_or(0.0)
    }

    pub fn set_virtual_key_skills(&self, id: &str, skills: Option<Vec<String>>) -> Result<(), String> {
        let json = skills.as_ref().and_then(|s| serde_json::to_string(s).ok());
        let conn = self.conn.lock();
        conn.execute("UPDATE keys SET default_skills = ?1 WHERE id = ?2", params![json, id]).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn toggle_virtual_key(&self, id: &str) -> Result<VirtualKeyRecord, String> {
        let conn = self.conn.lock();
        conn.execute("UPDATE keys SET enabled = 1 - enabled WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
        drop(conn);
        self.list_virtual_keys().into_iter().find(|k| k.id == id).ok_or_else(|| "Key not found".to_string())
    }

    pub fn delete_virtual_key(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        let rows = conn.execute("DELETE FROM keys WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
        Ok(rows > 0)
    }

    /// Looks up a virtual key by its plaintext secret.
    pub fn find_virtual_key(&self, secret: &str) -> Option<VirtualKeyRecord> {
        let id: String = {
            let conn = self.conn.lock();
            conn.query_row("SELECT id FROM keys WHERE key_hash = ?1", params![hash_key(secret)], |r| r.get(0)).ok()?
        };
        self.list_virtual_keys().into_iter().find(|k| k.id == id)
    }

    pub fn key_requests_since(&self, id: &str, since: f64) -> i64 {
        let conn = self.conn.lock();
        conn.query_row("SELECT COUNT(*) FROM usage WHERE key_id = ?1 AND ts >= ?2", params![id, since], |r| r.get(0)).unwrap_or(0)
    }

    pub fn touch_virtual_key(&self, id: &str, input_tokens: i64, output_tokens: i64) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "UPDATE keys SET last_used_at = ?1, total_requests = total_requests + 1, total_input_tokens = total_input_tokens + ?2, total_output_tokens = total_output_tokens + ?3 WHERE id = ?4",
            params![now(), input_tokens, output_tokens, id],
        );
    }
}

impl GatewayStore {
    // ---- Settings --------------------------------------------------
    pub fn get_setting(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1").ok()?;
        stmt.query_row(params![key], |r| r.get(0)).ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.conn.lock();
        conn.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", params![key, value]).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_settings(&self) -> GatewaySettings {
        self.get_gateway_settings()
    }

    pub fn get_gateway_settings(&self) -> GatewaySettings {
        let strategy = self.get_setting("routing_strategy").unwrap_or_default();
        let client_id = self.get_setting("gemini_oauth_client_id").unwrap_or_default();
        let client_secret = self.get_setting("gemini_oauth_client_secret");
        let secret_masked = client_secret.as_ref().filter(|s| !s.is_empty()).map(|s| {
            if s.len() > 4 {
                format!("••••{}", &s[s.len() - 4..])
            } else {
                "••••".to_string()
            }
        });
        let configured = !client_id.is_empty() && client_secret.is_some();
        let routing_strategy = match strategy.as_str() {
            "round_robin" | "fill_first" => strategy,
            _ => "priority".to_string(),
        };
        GatewaySettings {
            routing_strategy,
            fallback_order: if self.get_setting("fallback_order").as_deref() == Some("account_first") {
                "account_first".into()
            } else {
                "model_first".into()
            },
            provider_priority: self.get_setting("provider_priority").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
            auto_models_per_provider: self
                .get_setting("auto_models_per_provider")
                .and_then(|v| v.parse().ok())
                .filter(|n| *n > 0)
                .unwrap_or(2),
            cooldown_secs: self.get_setting("cooldown_secs").and_then(|v| v.parse().ok()).unwrap_or(60),
            token_saver: self.get_setting("token_saver").as_deref() == Some("true"),
            import_antigravity_usage: crate::local_usage::enabled(self),
            gemini_oauth_client_id: client_id,
            gemini_oauth_client_secret_masked: secret_masked,
            gemini_oauth_configured: configured,
        }
    }
}
