//! Full eay-workspace chat sessions (messages, canvas artifacts, branch lineage, settings), stored
//! as the console's own JSON so it survives browser storage being cleared. Separate from the
//! trimmed `sessions` conversation memory the router keeps for the model.

use super::{now, query_rows, GatewayStore};
use rusqlite::params;
use serde_json::Value;

const MAX_ID_LEN: usize = 128;

impl GatewayStore {
    /// Sessions newest first, each the stored JSON object.
    pub fn list_workspace_sessions(&self, limit: i64) -> Vec<Value> {
        let conn = self.conn.lock();
        query_rows(&conn, "SELECT data FROM workspace_sessions ORDER BY updated_at DESC LIMIT ?1", params![limit.clamp(1, 2000)], |r| {
            Ok(serde_json::from_str::<Value>(&r.get::<_, String>(0)?).unwrap_or(Value::Null))
        })
        .into_iter()
        .filter(Value::is_object)
        .collect()
    }

    /// Fetches a single stored workspace session by id, if present.
    pub fn get_workspace_session(&self, id: &str) -> Option<Value> {
        let conn = self.conn.lock();
        conn.query_row("SELECT data FROM workspace_sessions WHERE id = ?1", params![id.trim()], |r| r.get::<_, String>(0))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_object)
    }

    /// Inserts or replaces a session. `data.id` must match `id`; `data.updatedAt` (ms) orders the list.
    pub fn save_workspace_session(&self, id: &str, data: &Value) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() || id.len() > MAX_ID_LEN {
            return Err("Session id is required (max 128 characters)".into());
        }
        let Some(obj) = data.as_object() else {
            return Err("Session must be a JSON object".into());
        };
        if obj.get("id").and_then(Value::as_str) != Some(id) {
            return Err("Session body id does not match the URL".into());
        }
        let project = obj.get("projectId").and_then(Value::as_str).filter(|p| !p.is_empty());
        let updated_at = obj.get("updatedAt").and_then(Value::as_f64).map(|ms| ms / 1000.0).unwrap_or_else(now);
        let json = serde_json::to_string(data).map_err(|e| e.to_string())?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO workspace_sessions (id, project, data, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, project, json, updated_at],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_workspace_session(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM workspace_sessions WHERE id = ?1", params![id]).map(|n| n > 0).map_err(|e| e.to_string())
    }
}

const MAX_PREF_KEY_LEN: usize = 64;

impl GatewayStore {
    /// Console preferences that belong to the user, not the browser (project order, prompt
    /// templates, agent characters, custom themes…), as `{ key: value }`.
    pub fn workspace_prefs(&self) -> serde_json::Map<String, Value> {
        let conn = self.conn.lock();
        query_rows(&conn, "SELECT key, value FROM workspace_prefs", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .into_iter()
            .filter_map(|(k, v)| serde_json::from_str(&v).ok().map(|v| (k, v)))
            .collect()
    }

    pub fn set_workspace_pref(&self, key: &str, value: &Value) -> Result<(), String> {
        let valid = !key.is_empty() && key.len() <= MAX_PREF_KEY_LEN && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err("Preference key must be 1-64 letters, digits or `_`".into());
        }
        let json = serde_json::to_string(value).map_err(|e| e.to_string())?;
        let conn = self.conn.lock();
        conn.execute("INSERT OR REPLACE INTO workspace_prefs (key, value, updated_at) VALUES (?1, ?2, ?3)", params![key, json, now()])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn save_list_replace_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::new(dir.path()).unwrap();
        store.save_workspace_session("a", &json!({"id":"a","projectId":"p","updatedAt":1000.0,"messages":[]})).unwrap();
        store.save_workspace_session("b", &json!({"id":"b","updatedAt":2000.0})).unwrap();
        store.save_workspace_session("a", &json!({"id":"a","updatedAt":3000.0,"title":"new"})).unwrap();
        let list = store.list_workspace_sessions(10);
        assert_eq!(list.iter().map(|v| v["id"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(list[0]["title"], "new");
        assert!(store.save_workspace_session("x", &json!({"id":"y"})).is_err());
        assert!(store.save_workspace_session("x", &json!([1])).is_err());
        assert!(store.delete_workspace_session("a").unwrap());
        assert!(!store.delete_workspace_session("a").unwrap());
        assert_eq!(store.list_workspace_sessions(10).len(), 1);
    }

    #[test]
    fn prefs_round_trip_and_reject_bad_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::new(dir.path()).unwrap();
        store.set_workspace_pref("eay_project_order_v1", &json!(["b", "a"])).unwrap();
        store.set_workspace_pref("eay_project_order_v1", &json!(["a"])).unwrap();
        assert_eq!(store.workspace_prefs()["eay_project_order_v1"], json!(["a"]));
        assert!(store.set_workspace_pref("../etc", &json!(1)).is_err());
        assert!(store.set_workspace_pref("", &json!(1)).is_err());
    }
}
