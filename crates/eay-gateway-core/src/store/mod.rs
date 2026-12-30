mod access;
mod accounts;
mod battles;
mod models;
mod providers;
mod tasks;
mod usage;
mod workspace;

#[cfg(test)]
mod tests;

pub use models::{
    AccountRecord, AgentProfile, BattleRecord, BenchmarkRunRecord, EloRatingRecord, GatewaySettings, McpServerRecord, ProjectRecord,
    ProviderRecord, SkillRecord, TeamRecord, UsageEntry, VirtualKeyRecord,
};
pub use tasks::{
    call_task_tool, task_tools, AcceptanceCriterion, CreateTaskInput, ProjectTaskDetail, ProjectTaskRecord, TaskCommentRecord,
    TaskRunRecord, UpdateTaskPatch, TASKS_SERVER,
};

use crate::cipher::Cipher;
use parking_lot::Mutex;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const KEY_PREFIX: &str = "gw-sk-";

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn hash_key(secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}

/// Runs a read query; a broken database logs and yields no rows instead of panicking.
pub(super) fn query_rows<T, P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Vec<T> {
    let run = || -> rusqlite::Result<Vec<T>> {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params, map)?.flatten().collect();
        Ok(rows)
    };
    run().unwrap_or_else(|e| {
        tracing::warn!("[gateway db] query failed: {e}");
        Vec::new()
    })
}

/// Until when a bucket rests, and why its provider refuses the account (`None` for a plain rate limit).
pub(super) type Cooldown = (f64, Option<String>);

#[derive(Clone)]
pub struct GatewayStore {
    pub(super) conn: Arc<Mutex<Connection>>,
    /// In-memory "skip until" unix times, keyed by account id or "apikey:<provider>".
    pub(super) cooldowns: Arc<Mutex<HashMap<String, Cooldown>>>,
    pub cipher: Cipher,
    pub directory: PathBuf,
}

impl GatewayStore {
    pub fn new<P: AsRef<Path>>(directory: P) -> Result<Self, String> {
        let dir = directory.as_ref();
        let _ = fs::create_dir_all(dir);
        let db_path = dir.join("gateway.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("Failed to open gateway.db: {}", e))?;
        // Concurrent chat + FS + session traffic shares one connection behind a mutex.
        // WAL lets readers proceed while a writer is mid-transaction; busy_timeout avoids
        // immediate SQLITE_BUSY under brief lock contention from another process/handle.
        conn.pragma_update(None, "journal_mode", "WAL").map_err(|e| format!("Failed to enable WAL: {e}"))?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| format!("Failed to set busy_timeout: {e}"))?;

        let cipher = Cipher::new(dir)?;
        let store = Self { conn: Arc::new(Mutex::new(conn)), cooldowns: Default::default(), cipher, directory: dir.to_path_buf() };
        store.init_tables()?;
        store.reset_orphaned_task_runs();
        Ok(store)
    }

    fn init_tables(&self) -> Result<(), String> {
        let conn = self.conn.lock();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS keys (
              id TEXT PRIMARY KEY, name TEXT NOT NULL, key_hash TEXT NOT NULL UNIQUE,
              key_prefix TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
              allowed_providers TEXT, rate_limit_per_min INTEGER,
              created_at REAL NOT NULL, last_used_at REAL,
              total_requests INTEGER NOT NULL DEFAULT 0,
              total_input_tokens INTEGER NOT NULL DEFAULT 0,
              total_output_tokens INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS providers (
              id TEXT PRIMARY KEY, enabled INTEGER NOT NULL DEFAULT 1,
              api_key TEXT, base_url TEXT, default_model TEXT, models TEXT,
              verified_at REAL, latency_ms INTEGER, error TEXT
            );
            CREATE TABLE IF NOT EXISTS combos (name TEXT PRIMARY KEY, targets TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS usage (
              id TEXT PRIMARY KEY, ts REAL NOT NULL, key_id TEXT, key_name TEXT,
              provider TEXT, model TEXT, input_tokens INTEGER, output_tokens INTEGER,
              duration_ms INTEGER, status TEXT, status_code INTEGER, error TEXT, streaming INTEGER
            );
            CREATE INDEX IF NOT EXISTS usage_ts ON usage(ts);
            CREATE TABLE IF NOT EXISTS accounts (
              id TEXT PRIMARY KEY, provider TEXT NOT NULL, label TEXT, email TEXT,
              connected_at REAL NOT NULL, refreshed_at REAL, last_error TEXT,
              sort_order INTEGER NOT NULL DEFAULT 0, enabled INTEGER NOT NULL DEFAULT 1,
              secret TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS accounts_provider ON accounts(provider, sort_order);
            CREATE TABLE IF NOT EXISTS settings (
              key TEXT PRIMARY KEY, value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS skills (
              name TEXT PRIMARY KEY, description TEXT NOT NULL DEFAULT '',
              prompt TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
              updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS agents (
              name TEXT PRIMARY KEY, description TEXT NOT NULL DEFAULT '',
              model TEXT NOT NULL DEFAULT 'auto', skills TEXT NOT NULL DEFAULT '[]',
              personality TEXT NOT NULL DEFAULT '', temperature REAL,
              max_tokens INTEGER, enabled INTEGER NOT NULL DEFAULT 1,
              updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS subagent_runs (
              id TEXT PRIMARY KEY, data TEXT NOT NULL, updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions (
              id TEXT PRIMARY KEY, messages TEXT NOT NULL DEFAULT '[]',
              updated_at REAL NOT NULL, team TEXT
            );
            CREATE TABLE IF NOT EXISTS session_messages (
              session_id TEXT NOT NULL, seq INTEGER NOT NULL, message TEXT NOT NULL,
              PRIMARY KEY (session_id, seq)
            );
            CREATE TABLE IF NOT EXISTS teams (
              id TEXT PRIMARY KEY, name TEXT NOT NULL, lead TEXT NOT NULL,
              members TEXT NOT NULL DEFAULT '[]', updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS projects (
              id TEXT PRIMARY KEY, name TEXT NOT NULL, instructions TEXT NOT NULL DEFAULT '',
              metadata TEXT NOT NULL DEFAULT '{}', created_at REAL NOT NULL, updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS mcp_servers (
              name TEXT PRIMARY KEY, transport TEXT NOT NULL DEFAULT 'stdio',
              command TEXT, args TEXT NOT NULL DEFAULT '[]',
              env TEXT NOT NULL DEFAULT '{}', url TEXT,
              enabled INTEGER NOT NULL DEFAULT 1, updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS battles (
              id TEXT PRIMARY KEY, mode TEXT NOT NULL DEFAULT 'blind',
              category TEXT, data TEXT NOT NULL, created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS battles_created ON battles(created_at DESC);
            CREATE TABLE IF NOT EXISTS elo_ratings (
              fighter TEXT PRIMARY KEY, rating REAL NOT NULL DEFAULT 1200.0,
              wins INTEGER NOT NULL DEFAULT 0, losses INTEGER NOT NULL DEFAULT 0,
              ties INTEGER NOT NULL DEFAULT 0, matches INTEGER NOT NULL DEFAULT 0,
              updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS benchmarks (
              id TEXT PRIMARY KEY, suite_id TEXT NOT NULL, name TEXT NOT NULL,
              data TEXT NOT NULL, created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS benchmarks_created ON benchmarks(created_at DESC);
            CREATE TABLE IF NOT EXISTS workspace_sessions (
              id TEXT PRIMARY KEY, project TEXT, data TEXT NOT NULL, updated_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS workspace_sessions_updated ON workspace_sessions(updated_at DESC);
            CREATE TABLE IF NOT EXISTS workspace_prefs (
              key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS tasks (
              id TEXT PRIMARY KEY,
              project_id TEXT NOT NULL,
              seq_num INTEGER NOT NULL,
              task_key TEXT NOT NULL,
              title TEXT NOT NULL,
              description TEXT NOT NULL DEFAULT '',
              acceptance_criteria TEXT NOT NULL DEFAULT '[]',
              status TEXT NOT NULL DEFAULT 'backlog',
              priority TEXT NOT NULL DEFAULT 'medium',
              labels TEXT NOT NULL DEFAULT '[]',
              assignee_kind TEXT NOT NULL DEFAULT 'none',
              assignee_id TEXT,
              skills TEXT NOT NULL DEFAULT '[]',
              target_repo TEXT,
              branch_name TEXT,
              session_id TEXT,
              active_run_id TEXT,
              github_repo TEXT,
              github_issue_number INTEGER,
              github_synced_at REAL,
              position REAL NOT NULL DEFAULT 0,
              created_by TEXT NOT NULL DEFAULT 'user',
              created_at REAL NOT NULL,
              updated_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS tasks_project_status ON tasks(project_id, status, position);
            CREATE UNIQUE INDEX IF NOT EXISTS tasks_project_seq ON tasks(project_id, seq_num);
            CREATE TABLE IF NOT EXISTS task_dependencies (
              blocker_id TEXT NOT NULL,
              blocked_id TEXT NOT NULL,
              PRIMARY KEY (blocker_id, blocked_id)
            );
            CREATE INDEX IF NOT EXISTS task_deps_blocked ON task_dependencies(blocked_id);
            CREATE TABLE IF NOT EXISTS task_comments (
              id TEXT PRIMARY KEY,
              task_id TEXT NOT NULL,
              author_kind TEXT NOT NULL DEFAULT 'user',
              author_name TEXT NOT NULL DEFAULT '',
              body TEXT NOT NULL,
              created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS task_comments_task ON task_comments(task_id, created_at);
            CREATE TABLE IF NOT EXISTS task_runs (
              id TEXT PRIMARY KEY,
              task_id TEXT NOT NULL,
              run_id TEXT,
              session_id TEXT,
              started_at REAL NOT NULL,
              finished_at REAL,
              outcome TEXT NOT NULL DEFAULT 'running',
              summary TEXT NOT NULL DEFAULT '',
              tokens INTEGER NOT NULL DEFAULT 0,
              cost_usd REAL NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS task_runs_task ON task_runs(task_id, started_at DESC);
            "#,
        )
        .map_err(|e| format!("Failed to init gateway schema: {}", e))?;
        let _ = conn.execute("ALTER TABLE accounts ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1", []);
        let _ = conn.execute("ALTER TABLE skills ADD COLUMN source TEXT NOT NULL DEFAULT ''", []);
        let _ = conn.execute("ALTER TABLE keys ADD COLUMN default_skills TEXT", []);
        let _ = conn.execute("ALTER TABLE keys ADD COLUMN max_tokens_budget INTEGER", []);
        let _ = conn.execute("ALTER TABLE keys ADD COLUMN max_cost_usd REAL", []);
        let _ = conn.execute("ALTER TABLE keys ADD COLUMN max_concurrent INTEGER", []);
        let _ = conn.execute("ALTER TABLE keys ADD COLUMN tool_policy TEXT", []);
        let _ = conn.execute("ALTER TABLE agents ADD COLUMN tool_policy TEXT", []);
        let _ = conn.execute("ALTER TABLE agents ADD COLUMN mcp TEXT NOT NULL DEFAULT '[]'", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN team TEXT", []);
        let _ = conn.execute("ALTER TABLE mcp_servers ADD COLUMN headers TEXT NOT NULL DEFAULT '{}'", []);
        let _ = conn.execute("ALTER TABLE providers ADD COLUMN synced_models TEXT", []);
        let _ = conn.execute("ALTER TABLE providers ADD COLUMN models_synced_at REAL", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN cached_tokens INTEGER", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN cost REAL", []);
        // Cache writes that live 5 minutes and 1 hour: Claude bills them above fresh input.
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN cache_write_tokens INTEGER", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN cache_write_1h_tokens INTEGER", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN agent TEXT", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN team TEXT", []);
        // Before the project columns: this rebuilds `teams`, and a column added earlier would be lost.
        migrate_named_teams(&conn)?;
        // Projects group keys, teams, sessions and usage under one id (`prj_…`).
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN project TEXT", []);
        let _ = conn.execute("ALTER TABLE keys ADD COLUMN project TEXT", []);
        let _ = conn.execute("ALTER TABLE teams ADD COLUMN project TEXT", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN project TEXT", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS usage_project ON usage(project, ts)", []);
        let _ = conn.execute("ALTER TABLE projects ADD COLUMN root TEXT", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN title TEXT", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN source TEXT", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN app TEXT", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN saved_chars INTEGER", []);
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN account_id TEXT", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS usage_account ON usage(account_id, ts)", []);
        // Project Cortex savings: per-request flag, plus per-run counters for file reads and turns.
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN cortex INTEGER", []);
        let _ = conn.execute(
            "CREATE TABLE IF NOT EXISTS cortex_runs (
               id TEXT PRIMARY KEY, ts REAL NOT NULL, project TEXT NOT NULL, cortex INTEGER NOT NULL,
               turns INTEGER NOT NULL, file_reads INTEGER NOT NULL, cortex_calls INTEGER NOT NULL,
               core_tokens INTEGER NOT NULL
             )",
            [],
        );
        // The client request a row belongs to, so a run's tokens and cost can be added up.
        let _ = conn.execute("ALTER TABLE usage ADD COLUMN run TEXT", []);
        let _ = conn.execute("ALTER TABLE cortex_runs ADD COLUMN run TEXT", []);
        // Files whose usage was imported, and how they looked then.
        let _ = conn.execute("CREATE TABLE IF NOT EXISTS usage_imports (file TEXT PRIMARY KEY, stamp TEXT NOT NULL)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS cortex_runs_project ON cortex_runs(project, ts)", []);
        let _ = conn.execute("ALTER TABLE mcp_servers ADD COLUMN account_label TEXT", []);
        // Durable virtual-key rate windows (survive gateway restart).
        let _ = conn.execute(
            "CREATE TABLE IF NOT EXISTS key_rate_hits (
               key_id TEXT NOT NULL,
               ts REAL NOT NULL
             )",
            [],
        );
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS key_rate_hits_key_ts ON key_rate_hits(key_id, ts)", []);
        migrate_session_messages(&conn)?;
        backfill_zero_usage_costs(&conn);
        Ok(())
    }
}

/// Recomputes `usage.cost` for historical rows that were logged with `0.0` before a model
/// was added to `crate::pricing`. Runs quickly on startup and only updates rows whose new
/// estimated cost is > 0.
fn backfill_zero_usage_costs(conn: &Connection) {
    let updates: Vec<(f64, String)> = {
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, model, COALESCE(input_tokens, 0), COALESCE(output_tokens, 0), COALESCE(cached_tokens, 0),
                    COALESCE(cache_write_tokens, 0), COALESCE(cache_write_1h_tokens, 0)
             FROM usage
             WHERE (cost IS NULL OR cost = 0) AND model IS NOT NULL AND model != ''
               AND (COALESCE(input_tokens, 0) > 0 OR COALESCE(output_tokens, 0) > 0)",
        ) else {
            return;
        };
        let Ok(iter) = stmt.query_map([], |r| {
            let model = r.get::<_, String>(1)?;
            let cost = crate::pricing::cost(&model, r.get(2)?, r.get(3)?, r.get(4)?, (r.get(5)?, r.get(6)?));
            Ok((cost, r.get::<_, String>(0)?))
        }) else {
            return;
        };
        iter.filter_map(Result::ok).filter(|(cost, _)| *cost > 0.0).collect()
    };

    if updates.is_empty() {
        return;
    }

    if conn.execute_batch("BEGIN IMMEDIATE").is_ok() {
        if let Ok(mut stmt) = conn.prepare("UPDATE usage SET cost = ?1 WHERE id = ?2") {
            for (cost, id) in updates {
                let _ = stmt.execute(rusqlite::params![cost, id]);
            }
        }
        let _ = conn.execute_batch("COMMIT");
    }
}

/// Conversations used to be one JSON array in `sessions.messages`. Moves each message to its own row, so
/// a long chat is appended to instead of rewritten and listing sessions never reads the text.
fn migrate_session_messages(conn: &Connection) -> Result<(), String> {
    let old = "messages != '[]' AND json_valid(messages)";
    let result = conn.execute_batch(&format!(
        "BEGIN IMMEDIATE;
         INSERT INTO session_messages (session_id, seq, message)
           SELECT s.id, (SELECT COALESCE(MAX(seq) + 1, 0) FROM session_messages WHERE session_id = s.id) + m.key, m.value
           FROM (SELECT id, messages FROM sessions WHERE {old}) s, json_each(s.messages) m;
         UPDATE sessions SET messages = '[]' WHERE {old};
         COMMIT;"
    ));
    result.map_err(|e| {
        let _ = conn.execute_batch("ROLLBACK");
        format!("Failed to move session messages: {e}")
    })
}

/// The first draft of `teams` used the name as its primary key. Give each row an id and point
/// sessions at that id, so renaming a team does not drop its chats.
fn migrate_named_teams(conn: &Connection) -> Result<(), String> {
    let has_id = conn
        .prepare("PRAGMA table_info(teams)")
        .and_then(|mut stmt| {
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            Ok(cols.filter_map(Result::ok).any(|c| c == "id"))
        })
        .unwrap_or(false);
    if has_id {
        return Ok(());
    }
    conn.execute_batch(
        "CREATE TABLE teams_v2 (
            id TEXT PRIMARY KEY, name TEXT NOT NULL, lead TEXT NOT NULL,
            members TEXT NOT NULL DEFAULT '[]', updated_at REAL NOT NULL
        );",
    )
    .map_err(|e| e.to_string())?;
    let mut stmt = conn.prepare("SELECT name, lead, members, updated_at FROM teams").map_err(|e| e.to_string())?;
    let rows: Vec<(String, String, String, f64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    for (name, lead, members, updated_at) in rows {
        let id = format!("tm_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        conn.execute(
            "INSERT INTO teams_v2 (id, name, lead, members, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, name, lead, members, updated_at],
        )
        .map_err(|e| e.to_string())?;
        let _ = conn.execute("UPDATE sessions SET team = ?1 WHERE team = ?2", rusqlite::params![id, name]);
    }
    conn.execute_batch("DROP TABLE teams; ALTER TABLE teams_v2 RENAME TO teams;").map_err(|e| e.to_string())?;
    Ok(())
}
