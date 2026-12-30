use super::{now, query_rows, GatewayStore, ProviderRecord};
use rusqlite::params;

fn map_provider_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderRecord> {
    let id: String = row.get(0)?;
    let enabled: bool = row.get(1)?;
    let api_key: Option<String> = row.get(2)?;
    let base_url: Option<String> = row.get(3)?;
    let default_model: Option<String> = row.get(4)?;
    let models_json: Option<String> = row.get(5)?;
    let verified_at: Option<f64> = row.get(6)?;
    let latency_ms: Option<i64> = row.get(7)?;
    let error: Option<String> = row.get(8)?;
    let models = models_json.and_then(|j| serde_json::from_str::<Vec<String>>(&j).ok()).unwrap_or_default();

    Ok(ProviderRecord {
        id,
        enabled,
        base_url,
        default_model,
        models,
        verified_at,
        latency_ms,
        error,
        has_key: api_key.is_some_and(|k| !k.is_empty()),
    })
}

impl GatewayStore {
    // ---- Providers (API Keys) ---------------------------------------
    pub fn list_providers(&self) -> Vec<ProviderRecord> {
        let conn = self.conn.lock();
        query_rows(
            &conn,
            "SELECT id, enabled, api_key, base_url, default_model, models, verified_at, latency_ms, error FROM providers",
            [],
            map_provider_row,
        )
    }

    pub fn save_provider_key(&self, provider_id: &str, raw_key: &str) -> Result<(), String> {
        let encrypted = self.cipher.encrypt(raw_key)?;
        self.clear_cooldown(&format!("apikey:{provider_id}"));
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO providers (id, api_key, enabled) VALUES (?1, ?2, 1)
            ON CONFLICT(id) DO UPDATE SET api_key = ?2, enabled = 1
            "#,
            params![provider_id, encrypted],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_provider_key(&self, provider_id: &str) -> Option<String> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT api_key FROM providers WHERE id = ?1").ok()?;
        let enc: Option<String> = stmt.query_row(params![provider_id], |r| r.get(0)).ok()?;
        enc.and_then(|blob| self.cipher.decrypt(&blob).ok())
    }

    pub fn get_provider_record(&self, provider_id: &str) -> Option<ProviderRecord> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, enabled, api_key, base_url, default_model, models, verified_at, latency_ms, error FROM providers WHERE id = ?1",
            )
            .ok()?;
        stmt.query_row(params![provider_id], map_provider_row).ok()
    }

    pub fn set_provider_verification(&self, provider_id: &str, latency_ms: Option<i64>, error: Option<&str>) -> Result<(), String> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE providers SET latency_ms = ?1, error = ?2, verified_at = ?3 WHERE id = ?4",
            params![latency_ms, error, now(), provider_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn set_synced_models(&self, provider_id: &str, models: &[String]) -> Result<(), String> {
        let json_str = serde_json::to_string(models).map_err(|e| e.to_string())?;
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO providers (id, enabled, synced_models, models_synced_at) VALUES (?1, 1, ?2, ?3)
            ON CONFLICT(id) DO UPDATE SET synced_models = ?2, models_synced_at = ?3
            "#,
            params![provider_id, json_str, now()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Models last fetched from the provider (empty if never synced) and when.
    pub fn get_synced_models(&self, provider_id: &str) -> (Vec<String>, Option<f64>) {
        let conn = self.conn.lock();
        conn.query_row("SELECT synced_models, models_synced_at FROM providers WHERE id = ?1", params![provider_id], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<f64>>(1)?))
        })
        .map(|(j, at)| (j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(), at))
        .unwrap_or_default()
    }

    /// What pickers show: the user's custom models, then the provider's live list
    /// (or the built-in seeds when it was never synced).
    pub fn display_models(&self, provider_id: &str, seed: &[&str]) -> Vec<String> {
        let mut out = self.get_provider_custom_models(provider_id);
        let (synced, _) = self.get_synced_models(provider_id);
        let base: Vec<String> = if synced.is_empty() { seed.iter().map(|s| s.to_string()).collect() } else { synced };
        for m in base {
            if !out.contains(&m) {
                out.push(m);
            }
        }
        out
    }

    // ---- Provider Connect / Disconnect -----------------------------
    pub fn connect_provider(&self, provider_id: &str, api_key: &str, base_url: Option<&str>) -> Result<(), String> {
        let encrypted = self.cipher.encrypt(api_key)?;
        self.clear_cooldown(&format!("apikey:{provider_id}"));
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO providers (id, api_key, base_url, enabled, verified_at)
            VALUES (?1, ?2, ?3, 1, ?4)
            ON CONFLICT(id) DO UPDATE SET api_key = ?2, base_url = coalesce(?3, base_url), enabled = 1, verified_at = ?4
            "#,
            params![provider_id, encrypted, base_url, now()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn disconnect_provider(&self, provider_id: &str) -> Result<(), String> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE providers SET api_key = NULL, enabled = 0, synced_models = NULL, models_synced_at = NULL WHERE id = ?1",
            params![provider_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn is_provider_enabled(&self, provider_id: &str) -> bool {
        let conn = self.conn.lock();
        conn.query_row("SELECT enabled FROM providers WHERE id = ?1", params![provider_id], |r| r.get::<_, i64>(0))
            .map(|v| v != 0)
            .unwrap_or(true)
    }

    pub fn set_provider_enabled(&self, provider_id: &str, enabled: Option<bool>) -> Result<bool, String> {
        let conn = self.conn.lock();
        let current: Option<i64> = conn.query_row("SELECT enabled FROM providers WHERE id = ?1", params![provider_id], |r| r.get(0)).ok();
        let next = enabled.unwrap_or_else(|| current.map(|v| v == 0).unwrap_or(false));
        if next {
            self.clear_cooldown(&format!("apikey:{provider_id}"));
        }
        let val = if next { 1 } else { 0 };
        conn.execute(
            r#"
            INSERT INTO providers (id, enabled) VALUES (?1, ?2)
            ON CONFLICT(id) DO UPDATE SET enabled = ?2
            "#,
            params![provider_id, val],
        )
        .map_err(|e| e.to_string())?;
        Ok(next)
    }

    pub fn get_provider_custom_models(&self, provider_id: &str) -> Vec<String> {
        let conn = self.conn.lock();
        let raw: Option<String> =
            conn.query_row("SELECT models FROM providers WHERE id = ?1", params![provider_id], |r| r.get(0)).ok().flatten();
        raw.and_then(|j| serde_json::from_str::<Vec<String>>(&j).ok()).unwrap_or_default()
    }

    pub fn set_provider_models(&self, provider_id: &str, models: &[String]) -> Result<Vec<String>, String> {
        let mut cleaned = Vec::new();
        for m in models {
            let trimmed = m.trim();
            if !trimmed.is_empty() && !cleaned.iter().any(|x| x == trimmed) {
                cleaned.push(trimmed.to_string());
            }
        }
        let json_str = serde_json::to_string(&cleaned).map_err(|e| e.to_string())?;
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO providers (id, enabled, models) VALUES (?1, 1, ?2)
            ON CONFLICT(id) DO UPDATE SET models = ?2
            "#,
            params![provider_id, json_str],
        )
        .map_err(|e| e.to_string())?;
        Ok(cleaned)
    }

    pub fn add_provider_model(&self, provider_id: &str, model: &str) -> Result<Vec<String>, String> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err("Model name cannot be empty".into());
        }
        let mut current = self.get_provider_custom_models(provider_id);
        if !current.iter().any(|m| m == trimmed) {
            current.push(trimmed.to_string());
        }
        self.set_provider_models(provider_id, &current)
    }

    pub fn remove_provider_model(&self, provider_id: &str, model: &str) -> Result<Vec<String>, String> {
        let target = model.trim();
        let mut current = self.get_provider_custom_models(provider_id);
        current.retain(|m| m != target);
        self.set_provider_models(provider_id, &current)
    }

    /// Promotes an extra API key (stored in `accounts`) to be the provider's primary key.
    /// If a primary key already exists, it is swapped into that extra-key slot so no key is lost.
    pub fn promote_provider_key(&self, provider_id: &str, account_id: &str) -> Result<(), String> {
        let accounts = self.list_accounts();
        let target = accounts
            .iter()
            .find(|a| a.provider == provider_id && a.id == account_id)
            .ok_or_else(|| format!("Extra key '{account_id}' not found for provider '{provider_id}'"))?;
        let new_primary = target
            .cred
            .get("api_key")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Selected account does not contain an API key".to_string())?
            .to_string();

        let old_primary = self.get_provider_key(provider_id).map(|k| k.trim().to_string()).filter(|k| !k.is_empty());

        let enc_new_primary = self.cipher.encrypt(&new_primary)?;
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO providers (id, api_key, enabled) VALUES (?1, ?2, 1)
            ON CONFLICT(id) DO UPDATE SET api_key = ?2, enabled = 1
            "#,
            params![provider_id, enc_new_primary],
        )
        .map_err(|e| e.to_string())?;

        if let Some(old_key) = old_primary {
            let chars: Vec<char> = old_key.chars().collect();
            let tail: String = chars[chars.len().saturating_sub(4)..].iter().collect();
            let old_label = format!("Key …{tail}");
            let old_cred = serde_json::json!({ "api_key": old_key }).to_string();
            let enc_old_cred = self.cipher.encrypt(&old_cred)?;
            conn.execute(
                "UPDATE accounts SET secret = ?1, label = ?2, sort_order = -1, enabled = 1, last_error = NULL, refreshed_at = ?3 WHERE provider = ?4 AND id = ?5",
                params![enc_old_cred, old_label, now(), provider_id, account_id],
            )
            .map_err(|e| e.to_string())?;
        } else {
            conn.execute("DELETE FROM accounts WHERE provider = ?1 AND id = ?2", params![provider_id, account_id])
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::GatewayStore;
    use serde_json::json;

    #[test]
    fn promote_provider_key_swaps_primary_and_extra_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::new(dir.path()).unwrap();
        store.connect_provider("nvidia", "nvapi-primary-1111", None).unwrap();
        let extra_id = store.save_account("nvidia", &json!({ "api_key": "nvapi-backup-2222" }), Some("backup"), None).unwrap();

        store.promote_provider_key("nvidia", &extra_id).unwrap();

        assert_eq!(store.get_provider_key("nvidia").as_deref(), Some("nvapi-backup-2222"));
        let accs: Vec<_> = store.list_accounts().into_iter().filter(|a| a.provider == "nvidia").collect();
        assert_eq!(accs.len(), 1);
        assert_eq!(accs[0].id, extra_id);
        assert_eq!(accs[0].cred["api_key"].as_str(), Some("nvapi-primary-1111"));
        assert_eq!(accs[0].label.as_deref(), Some("Key …1111"));
    }
}
