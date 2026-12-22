use super::super::{now, query_rows, GatewayStore, ProjectRecord};
use rusqlite::params;
use serde_json::Value;
use uuid::Uuid;

impl GatewayStore {
    // ---- Projects (an app's container for keys, teams, sessions, usage) ----
    pub fn list_projects(&self) -> Vec<ProjectRecord> {
        let conn = self.conn.lock();
        query_rows(
            &conn,
            "SELECT id, name, instructions, metadata, created_at, updated_at, root FROM projects ORDER BY name ASC, id ASC",
            [],
            |r| {
                Ok(ProjectRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    instructions: r.get(2)?,
                    metadata: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or(Value::Null),
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    root: r.get(6)?,
                })
            },
        )
    }

    pub fn get_project(&self, id: &str) -> Option<ProjectRecord> {
        self.list_projects().into_iter().find(|p| p.id == id)
    }

    /// Creates (`id` None → `prj_…`) or updates a project. `metadata` must be a JSON object and is
    /// stored as the app sent it; the gateway never reads it. `root` must already be checked
    /// (see [`crate::workspace::prepare_root`]).
    pub fn save_project(
        &self,
        id: Option<&str>,
        name: &str,
        instructions: &str,
        metadata: &Value,
        root: Option<&str>,
    ) -> Result<ProjectRecord, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            return Err("Project name must be 1-100 characters".into());
        }
        if instructions.len() > 20_000 {
            return Err("Project instructions are limited to 20000 bytes".into());
        }
        let metadata = if metadata.is_null() { Value::Object(Default::default()) } else { metadata.clone() };
        if !metadata.is_object() {
            return Err("Project metadata must be a JSON object".into());
        }
        let meta_json = serde_json::to_string(&metadata).map_err(|e| e.to_string())?;
        if meta_json.len() > 64 * 1024 {
            return Err("Project metadata is limited to 64 KB".into());
        }
        let existing =
            id.map(str::trim).filter(|s| !s.is_empty()).map(|i| self.get_project(i).ok_or_else(|| format!("Project '{i}' not found")));
        let (id, created_at) = match existing {
            Some(Ok(p)) => (p.id, p.created_at),
            Some(Err(e)) => return Err(e),
            None => (format!("prj_{}", &Uuid::new_v4().simple().to_string()[..12]), now()),
        };
        let updated_at = now();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO projects (id, name, instructions, metadata, created_at, updated_at, root) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, name, instructions, meta_json, created_at, updated_at, root],
        )
        .map_err(|e| e.to_string())?;
        Ok(ProjectRecord {
            id,
            name: name.to_string(),
            instructions: instructions.to_string(),
            metadata,
            root: root.map(str::to_string),
            created_at,
            updated_at,
        })
    }

    /// Deletes a project and unlinks what pointed at it. Keys, teams, sessions and usage stay;
    /// they just stop belonging to a project. Returns false if there was no such project.
    pub fn delete_project(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        let rows = conn.execute("DELETE FROM projects WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
        if rows > 0 {
            for table in ["keys", "teams", "sessions"] {
                conn.execute(&format!("UPDATE {table} SET project = NULL WHERE project = ?1"), params![id]).map_err(|e| e.to_string())?;
            }
        }
        Ok(rows > 0)
    }

    /// Links a key or a team to a project, or unlinks it with `None`. `kind` is `"keys"` or `"teams"`.
    pub fn set_project_link(&self, kind: &str, id: &str, project: Option<&str>) -> Result<(), String> {
        let table = match kind {
            "keys" => "keys",
            "teams" => "teams",
            other => return Err(format!("cannot link '{other}' to a project")),
        };
        if let Some(p) = project {
            if self.get_project(p).is_none() {
                return Err(format!("Project '{p}' not found"));
            }
        }
        let conn = self.conn.lock();
        let n = conn.execute(&format!("UPDATE {table} SET project = ?2 WHERE id = ?1"), params![id, project]).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("No {} with id '{id}'", if table == "keys" { "key" } else { "team" }));
        }
        Ok(())
    }

    /// The project a session belongs to, if one was bound.
    pub fn session_project(&self, id: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row("SELECT project FROM sessions WHERE id = ?1", params![id], |r| r.get::<_, Option<String>>(0)).ok().flatten()
    }

    /// Binds a session to a project the first time it is used there. Creates the row if needed.
    pub fn set_session_project(&self, id: &str, project: &str) -> Result<(), String> {
        let conn = self.conn.lock();
        let updated = conn.execute("UPDATE sessions SET project = ?2 WHERE id = ?1", params![id, project]).map_err(|e| e.to_string())?;
        if updated == 0 {
            conn.execute("INSERT INTO sessions (id, messages, updated_at, project) VALUES (?1, '[]', ?2, ?3)", params![id, now(), project])
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    // ---- Sessions (Conversation Memory) ----------------------------
    /// The whole conversation, oldest first.
    pub fn get_session_messages(&self, id: &str) -> Vec<Value> {
        let conn = self.conn.lock();
        query_rows(&conn, "SELECT message FROM session_messages WHERE session_id = ?1 ORDER BY seq", params![id], |r| r.get::<_, String>(0))
            .iter()
            .filter_map(|m| serde_json::from_str(m).ok())
            .collect()
    }

    /// Replaces the whole conversation.
    pub fn save_session_messages(&self, id: &str, messages: &[Value]) -> Result<(), String> {
        self.write_session_messages(id, 0, messages)
    }

    /// Adds messages to the end of the conversation, creating the session when needed.
    pub fn append_session_messages(&self, id: &str, messages: &[Value]) -> Result<(), String> {
        self.write_session_messages(id, i64::MAX as usize, messages)
    }

    /// Adds one turn after the first `keep(stored)` messages; the turn repeats the ones after that.
    pub(crate) fn save_session_turn(&self, id: &str, keep: impl Fn(&[Value]) -> usize, messages: &[Value]) -> Result<(), String> {
        let stored = self.get_session_messages(id);
        match keep(&stored) {
            n if n < stored.len() => self.write_session_messages(id, n, messages),
            _ => self.append_session_messages(id, messages),
        }
    }

    fn write_session_messages(&self, id: &str, keep: usize, messages: &[Value]) -> Result<(), String> {
        let mut conn = self.conn.lock();
        let mut write = || -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            if tx.execute("UPDATE sessions SET updated_at = ?2 WHERE id = ?1", params![id, now()])? == 0 {
                tx.execute("INSERT INTO sessions (id, messages, updated_at) VALUES (?1, '[]', ?2)", params![id, now()])?;
            }
            tx.execute("DELETE FROM session_messages WHERE session_id = ?1 AND seq >= ?2", params![id, keep as i64])?;
            for m in messages {
                tx.execute(
                    "INSERT INTO session_messages (session_id, seq, message)
                     VALUES (?1, (SELECT COALESCE(MAX(seq) + 1, 0) FROM session_messages WHERE session_id = ?1), ?2)",
                    params![id, m.to_string()],
                )?;
            }
            tx.commit()
        };
        write().map_err(|e| e.to_string())
    }

    /// The roster this session uses, if one was bound with `x-eay-team`.
    pub fn session_team(&self, id: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row("SELECT team FROM sessions WHERE id = ?1", params![id], |r| r.get::<_, Option<String>>(0)).ok().flatten()
    }

    /// Remembers which roster a session uses. Creates the session row when the chat has not started yet.
    pub fn set_session_team(&self, id: &str, team: &str) -> Result<(), String> {
        let conn = self.conn.lock();
        let updated = conn.execute("UPDATE sessions SET team = ?2 WHERE id = ?1", params![id, team]).map_err(|e| e.to_string())?;
        if updated == 0 {
            conn.execute("INSERT INTO sessions (id, messages, updated_at, team) VALUES (?1, '[]', ?2, ?3)", params![id, now(), team])
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Sessions, newest first: storage id, message count and last update. Message bodies are not
    /// loaded, so listing stays cheap however long the conversations are.
    pub fn list_sessions(&self, limit: usize) -> Vec<Value> {
        let conn = self.conn.lock();
        query_rows(
            &conn,
            "SELECT id, (SELECT COUNT(*) FROM session_messages WHERE session_id = sessions.id), updated_at, team, project, title
             FROM sessions ORDER BY updated_at DESC LIMIT ?1",
            params![limit as i64],
            |r| {
                let id: String = r.get(0)?;
                // `key:<key-id>:<sid>` or `local:<sid>`; older ids have no prefix.
                let (owner, name) = match id.split_once(':') {
                    Some(("local", rest)) => ("local".to_string(), rest.to_string()),
                    Some(("key", rest)) => match rest.split_once(':') {
                        Some((k, s)) => (format!("key:{k}"), s.to_string()),
                        None => ("unknown".to_string(), rest.to_string()),
                    },
                    _ => ("legacy".to_string(), id.clone()),
                };
                Ok(serde_json::json!({
                    "id": id, "session": name, "owner": owner,
                    "messages": r.get::<_, i64>(1)?, "updated_at": r.get::<_, f64>(2)?,
                    "team": r.get::<_, Option<String>>(3)?,
                    "project": r.get::<_, Option<String>>(4)?,
                    "title": r.get::<_, Option<String>>(5)?,
                }))
            },
        )
    }

    /// A person-given name for the session; empty clears it. Returns false if there is no such session.
    pub fn set_session_title(&self, id: &str, title: &str) -> Result<bool, String> {
        let title = title.trim();
        if title.chars().count() > 200 {
            return Err("Session title is limited to 200 characters".into());
        }
        let title = (!title.is_empty()).then_some(title);
        let conn = self.conn.lock();
        let rows = conn.execute("UPDATE sessions SET title = ?2 WHERE id = ?1", params![id, title]).map_err(|e| e.to_string())?;
        Ok(rows > 0)
    }

    pub fn session_title(&self, id: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row("SELECT title FROM sessions WHERE id = ?1", params![id], |r| r.get::<_, Option<String>>(0)).ok().flatten()
    }

    pub fn session_updated_at(&self, id: &str) -> Option<f64> {
        let conn = self.conn.lock();
        conn.query_row("SELECT updated_at FROM sessions WHERE id = ?1", params![id], |r| r.get(0)).ok()
    }

    pub fn delete_session(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM session_messages WHERE session_id = ?1", params![id]).map_err(|e| e.to_string())?;
        let rows = conn.execute("DELETE FROM sessions WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
        Ok(rows > 0)
    }

    // ---- Subagent run history ------------------------------------------
    /// Keeps the newest 500 finished runs; enough history without unbounded growth.
    pub fn save_subagent_run(&self, run: &crate::engine::SubagentRun) {
        let Ok(data) = serde_json::to_string(run) else { return };
        let conn = self.conn.lock();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO subagent_runs (id, data, updated_at) VALUES (?1, ?2, ?3)",
            params![run.id, data, run.updated_at],
        );
        let _ =
            conn.execute("DELETE FROM subagent_runs WHERE id NOT IN (SELECT id FROM subagent_runs ORDER BY updated_at DESC LIMIT 500)", []);
    }

    pub fn list_subagent_runs(&self, limit: usize) -> Vec<crate::engine::SubagentRun> {
        let conn = self.conn.lock();
        let Ok(mut stmt) = conn.prepare("SELECT data FROM subagent_runs ORDER BY updated_at DESC LIMIT ?1") else { return Vec::new() };
        stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))
            .map(|rows| rows.filter_map(Result::ok).filter_map(|d| serde_json::from_str(&d).ok()).collect())
            .unwrap_or_default()
    }

    pub fn delete_subagent_run(&self, id: &str) {
        let _ = self.conn.lock().execute("DELETE FROM subagent_runs WHERE id = ?1", params![id]);
    }
}
