//! Project-scoped Tasks & Tickets store with cycle-safe DAG blocking edges,
//! monotonic project keys (`EAY-1`, `EAY-2`, ...), comments, and run history.

use super::{now, query_rows, GatewayStore};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

pub const VALID_STATUSES: &[&str] = &["backlog", "ready", "in_progress", "in_review", "done", "cancelled"];
pub const VALID_PRIORITIES: &[&str] = &["urgent", "high", "medium", "low"];
pub const VALID_ASSIGNEE_KINDS: &[&str] = &["none", "agent", "team", "model"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcceptanceCriterion {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskCommentRecord {
    pub id: String,
    pub task_id: String,
    pub author_kind: String,
    pub author_name: String,
    pub body: String,
    pub created_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRunRecord {
    pub id: String,
    pub task_id: String,
    pub run_id: Option<String>,
    pub session_id: Option<String>,
    pub started_at: f64,
    pub finished_at: Option<f64>,
    pub outcome: String,
    pub summary: String,
    pub tokens: i64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectTaskRecord {
    pub id: String,
    pub project_id: String,
    pub seq_num: i64,
    pub key: String,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    pub status: String,
    pub priority: String,
    pub labels: Vec<String>,
    pub assignee_kind: String,
    pub assignee_id: Option<String>,
    pub skills: Vec<String>,
    pub target_repo: Option<String>,
    pub branch_name: Option<String>,
    pub session_id: Option<String>,
    pub active_run_id: Option<String>,
    pub github_repo: Option<String>,
    pub github_issue_number: Option<i64>,
    pub github_synced_at: Option<f64>,
    pub position: f64,
    pub created_by: String,
    pub created_at: f64,
    pub updated_at: f64,
    /// Task IDs that must reach `done` before this task is unblocked.
    pub blocked_by: Vec<String>,
    /// Task IDs that are waiting on this task.
    pub blocks: Vec<String>,
    /// True when at least one task in `blocked_by` is not `done`.
    pub is_blocked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectTaskDetail {
    #[serde(flatten)]
    pub task: ProjectTaskRecord,
    pub comments: Vec<TaskCommentRecord>,
    pub runs: Vec<TaskRunRecord>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateTaskInput {
    #[serde(default)]
    pub temp_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub assignee_kind: Option<String>,
    #[serde(default)]
    pub assignee_id: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub target_repo: Option<String>,
    #[serde(default)]
    pub branch_name: Option<String>,
    #[serde(default)]
    pub position: Option<f64>,
    #[serde(default)]
    pub created_by: Option<String>,
    /// Existing task IDs that block this task.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Temp IDs within the same batch that block this task.
    #[serde(default)]
    pub blocked_by_temp_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateTaskPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Option<Vec<AcceptanceCriterion>>,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub labels: Option<Vec<String>>,
    pub assignee_kind: Option<String>,
    /// `Some(None)` clears assignee_id; `Some(Some(v))` sets it; `None` leaves untouched.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub assignee_id: Option<Option<String>>,
    pub skills: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub target_repo: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub branch_name: Option<Option<String>>,
    pub position: Option<f64>,
}

fn deserialize_double_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

fn project_key_prefix(project_name: &str) -> String {
    let letters: String = project_name.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).take(4).collect();
    if letters.is_empty() {
        "TSK".to_string()
    } else {
        letters
    }
}

fn normalize_enum(raw: Option<&str>, allowed: &[&str], default: &str, label: &str) -> Result<String, String> {
    let val = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(default).to_ascii_lowercase();
    if allowed.contains(&val.as_str()) {
        Ok(val)
    } else {
        Err(format!("Invalid {label} '{val}' (expected one of: {})", allowed.join(", ")))
    }
}

fn clean_opt_string(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn read_task_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectTaskRecord> {
    let ac_json: String = r.get(6)?;
    let labels_json: String = r.get(9)?;
    let skills_json: String = r.get(12)?;
    Ok(ProjectTaskRecord {
        id: r.get(0)?,
        project_id: r.get(1)?,
        seq_num: r.get(2)?,
        key: r.get(3)?,
        title: r.get(4)?,
        description: r.get(5)?,
        acceptance_criteria: serde_json::from_str(&ac_json).unwrap_or_default(),
        status: r.get(7)?,
        priority: r.get(8)?,
        labels: serde_json::from_str(&labels_json).unwrap_or_default(),
        assignee_kind: r.get(10)?,
        assignee_id: r.get(11)?,
        skills: serde_json::from_str(&skills_json).unwrap_or_default(),
        target_repo: r.get(13)?,
        branch_name: r.get(14)?,
        session_id: r.get(15)?,
        active_run_id: r.get(16)?,
        github_repo: r.get(17)?,
        github_issue_number: r.get(18)?,
        github_synced_at: r.get(19)?,
        position: r.get(20)?,
        created_by: r.get(21)?,
        created_at: r.get(22)?,
        updated_at: r.get(23)?,
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        is_blocked: false,
    })
}

const TASK_SELECT_COLS: &str = "id, project_id, seq_num, task_key, title, description, acceptance_criteria, status, priority, labels, assignee_kind, assignee_id, skills, target_repo, branch_name, session_id, active_run_id, github_repo, github_issue_number, github_synced_at, position, created_by, created_at, updated_at";

fn hydrate_dependencies(conn: &Connection, project_id: &str, tasks: &mut [ProjectTaskRecord]) {
    if tasks.is_empty() {
        return;
    }
    let edges = query_rows(
        conn,
        "SELECT d.blocker_id, d.blocked_id
         FROM task_dependencies d
         JOIN tasks t1 ON t1.id = d.blocker_id AND t1.project_id = ?1
         JOIN tasks t2 ON t2.id = d.blocked_id AND t2.project_id = ?1",
        params![project_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    );

    let status_by_id: HashMap<String, String> = tasks.iter().map(|t| (t.id.clone(), t.status.clone())).collect();
    let mut blocked_by_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut blocks_map: HashMap<String, Vec<String>> = HashMap::new();

    for (blocker_id, blocked_id) in edges {
        blocked_by_map.entry(blocked_id.clone()).or_default().push(blocker_id.clone());
        blocks_map.entry(blocker_id).or_default().push(blocked_id);
    }

    for t in tasks.iter_mut() {
        if let Some(mut list) = blocked_by_map.remove(&t.id) {
            list.sort();
            t.is_blocked = list.iter().any(|bid| status_by_id.get(bid).map(String::as_str) != Some("done"));
            t.blocked_by = list;
        }
        if let Some(mut list) = blocks_map.remove(&t.id) {
            list.sort();
            t.blocks = list;
        }
    }
}

/// Checks if adding `blocker_id -> blocked_id` would create a cycle in `project_id`.
/// A cycle exists iff `blocker_id` is already reachable from `blocked_id` by following existing
/// `blocker -> blocked` edges (or if `blocker_id == blocked_id`).
fn would_create_cycle(conn: &Connection, project_id: &str, blocker_id: &str, blocked_id: &str) -> bool {
    if blocker_id == blocked_id {
        return true;
    }
    let edges = query_rows(
        conn,
        "SELECT d.blocker_id, d.blocked_id
         FROM task_dependencies d
         JOIN tasks t ON t.id = d.blocker_id AND t.project_id = ?1",
        params![project_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    );
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    for (u, v) in edges {
        adj.entry(u).or_default().push(v);
    }
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(blocked_id.to_string());
    visited.insert(blocked_id.to_string());

    while let Some(cur) = queue.pop_front() {
        if let Some(nexts) = adj.get(&cur) {
            for nxt in nexts {
                if nxt == blocker_id {
                    return true;
                }
                if visited.insert(nxt.clone()) {
                    queue.push_back(nxt.clone());
                }
            }
        }
    }
    false
}

fn project_name_for_tasks(conn: &Connection, project_id: &str) -> Result<String, String> {
    conn.query_row("SELECT name FROM projects WHERE id = ?1", params![project_id], |r| r.get::<_, String>(0))
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Project '{project_id}' not found"))
}

fn next_seq_num(conn: &Connection, project_id: &str) -> i64 {
    conn.query_row("SELECT COALESCE(MAX(seq_num), 0) + 1 FROM tasks WHERE project_id = ?1", params![project_id], |r| r.get::<_, i64>(0))
        .unwrap_or(1)
}

fn task_exists_in_project(conn: &Connection, project_id: &str, task_id: &str) -> bool {
    conn.query_row("SELECT 1 FROM tasks WHERE id = ?1 AND project_id = ?2", params![task_id, project_id], |r| r.get::<_, i64>(0))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

fn insert_task_row(conn: &Connection, project_id: &str, prefix: &str, seq: i64, input: &CreateTaskInput) -> Result<String, String> {
    let title = input.title.trim();
    if title.is_empty() {
        return Err("Task title is required".into());
    }
    let status = normalize_enum(input.status.as_deref(), VALID_STATUSES, "backlog", "status")?;
    let priority = normalize_enum(input.priority.as_deref(), VALID_PRIORITIES, "medium", "priority")?;
    let assignee_kind = normalize_enum(input.assignee_kind.as_deref(), VALID_ASSIGNEE_KINDS, "none", "assignee_kind")?;
    let assignee_id = if assignee_kind == "none" { None } else { clean_opt_string(input.assignee_id.as_deref()) };
    let created_by = match input.created_by.as_deref().map(str::trim) {
        Some("agent") => "agent",
        _ => "user",
    };

    let id = format!("tsk_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let key = format!("{prefix}-{seq}");
    let ts = now();
    let position = input.position.unwrap_or(seq as f64 * 1000.0);
    let ac_json = serde_json::to_string(&input.acceptance_criteria).unwrap_or_else(|_| "[]".into());
    let labels_json = serde_json::to_string(&input.labels).unwrap_or_else(|_| "[]".into());
    let skills_json = serde_json::to_string(&input.skills).unwrap_or_else(|_| "[]".into());

    conn.execute(
        "INSERT INTO tasks (id, project_id, seq_num, task_key, title, description, acceptance_criteria, status, priority, labels, assignee_kind, assignee_id, skills, target_repo, branch_name, position, created_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            id,
            project_id,
            seq,
            key,
            title,
            input.description.trim(),
            ac_json,
            status,
            priority,
            labels_json,
            assignee_kind,
            assignee_id,
            skills_json,
            clean_opt_string(input.target_repo.as_deref()),
            clean_opt_string(input.branch_name.as_deref()),
            position,
            created_by,
            ts,
            ts,
        ],
    )
    .map_err(|e| format!("Failed to create task: {e}"))?;

    Ok(id)
}

impl GatewayStore {
    pub fn list_tasks(&self, project_id: &str) -> Result<Vec<ProjectTaskRecord>, String> {
        let conn = self.conn.lock();
        let _ = project_name_for_tasks(&conn, project_id)?;
        let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks WHERE project_id = ?1 ORDER BY position ASC, seq_num ASC");
        let mut tasks = query_rows(&conn, &sql, params![project_id], read_task_row);
        hydrate_dependencies(&conn, project_id, &mut tasks);
        Ok(tasks)
    }

    pub fn list_frontier_tasks(&self, project_id: &str) -> Result<Vec<ProjectTaskRecord>, String> {
        let all = self.list_tasks(project_id)?;
        Ok(all.into_iter().filter(|t| t.status == "ready" && !t.is_blocked).collect())
    }

    pub fn get_task_detail(&self, project_id: &str, task_id: &str) -> Result<Option<ProjectTaskDetail>, String> {
        let conn = self.conn.lock();
        let _ = project_name_for_tasks(&conn, project_id)?;
        let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks WHERE project_id = ?1 ORDER BY position ASC, seq_num ASC");
        let mut all = query_rows(&conn, &sql, params![project_id], read_task_row);
        hydrate_dependencies(&conn, project_id, &mut all);
        let Some(task) = all.into_iter().find(|t| t.id == task_id) else {
            return Ok(None);
        };
        let comments = query_rows(
            &conn,
            "SELECT id, task_id, author_kind, author_name, body, created_at FROM task_comments WHERE task_id = ?1 ORDER BY created_at ASC",
            params![task_id],
            |r| {
                Ok(TaskCommentRecord {
                    id: r.get(0)?,
                    task_id: r.get(1)?,
                    author_kind: r.get(2)?,
                    author_name: r.get(3)?,
                    body: r.get(4)?,
                    created_at: r.get(5)?,
                })
            },
        );
        let runs = query_rows(
            &conn,
            "SELECT id, task_id, run_id, session_id, started_at, finished_at, outcome, summary, tokens, cost_usd FROM task_runs WHERE task_id = ?1 ORDER BY started_at DESC",
            params![task_id],
            |r| {
                Ok(TaskRunRecord {
                    id: r.get(0)?,
                    task_id: r.get(1)?,
                    run_id: r.get(2)?,
                    session_id: r.get(3)?,
                    started_at: r.get(4)?,
                    finished_at: r.get(5)?,
                    outcome: r.get(6)?,
                    summary: r.get(7)?,
                    tokens: r.get(8)?,
                    cost_usd: r.get(9)?,
                })
            },
        );
        Ok(Some(ProjectTaskDetail { task, comments, runs }))
    }

    pub fn create_task(&self, project_id: &str, input: &CreateTaskInput) -> Result<ProjectTaskRecord, String> {
        let created_id = {
            let conn = self.conn.lock();
            let project_name = project_name_for_tasks(&conn, project_id)?;
            let prefix = project_key_prefix(&project_name);
            conn.execute_batch("BEGIN IMMEDIATE").map_err(|e| e.to_string())?;
            let result = (|| -> Result<String, String> {
                let seq = next_seq_num(&conn, project_id);
                let id = insert_task_row(&conn, project_id, &prefix, seq, input)?;
                for blocker_id in &input.blocked_by {
                    let b = blocker_id.trim();
                    if b.is_empty() {
                        continue;
                    }
                    if !task_exists_in_project(&conn, project_id, b) {
                        return Err(format!("Blocker task '{b}' not found in project"));
                    }
                    if would_create_cycle(&conn, project_id, b, &id) {
                        return Err(format!("Dependency cycle detected between '{b}' and '{id}'"));
                    }
                    conn.execute("INSERT OR IGNORE INTO task_dependencies (blocker_id, blocked_id) VALUES (?1, ?2)", params![b, id])
                        .map_err(|e| e.to_string())?;
                }
                Ok(id)
            })();
            match result {
                Ok(id) => {
                    conn.execute_batch("COMMIT").map_err(|e| e.to_string())?;
                    id
                }
                Err(err) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(err);
                }
            }
        };
        let all = self.list_tasks(project_id)?;
        all.into_iter().find(|t| t.id == created_id).ok_or_else(|| "Created task not found".into())
    }

    pub fn create_tasks_batch(&self, project_id: &str, inputs: &[CreateTaskInput]) -> Result<Vec<ProjectTaskRecord>, String> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let created_ids: Vec<String> = {
            let conn = self.conn.lock();
            let project_name = project_name_for_tasks(&conn, project_id)?;
            let prefix = project_key_prefix(&project_name);
            conn.execute_batch("BEGIN IMMEDIATE").map_err(|e| e.to_string())?;
            let result = (|| -> Result<Vec<String>, String> {
                let mut temp_map: HashMap<String, String> = HashMap::new();
                let mut ids: Vec<String> = Vec::with_capacity(inputs.len());

                for (seq, input) in (next_seq_num(&conn, project_id)..).zip(inputs.iter()) {
                    let id = insert_task_row(&conn, project_id, &prefix, seq, input)?;
                    if let Some(tid) = input.temp_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        temp_map.insert(tid.to_string(), id.clone());
                    }
                    ids.push(id);
                }

                for (input, blocked_id) in inputs.iter().zip(ids.iter()) {
                    let mut blockers: Vec<String> = Vec::new();
                    for b in &input.blocked_by {
                        let clean = b.trim();
                        if !clean.is_empty() {
                            blockers.push(clean.to_string());
                        }
                    }
                    for tid in &input.blocked_by_temp_ids {
                        let clean = tid.trim();
                        if clean.is_empty() {
                            continue;
                        }
                        let resolved = temp_map.get(clean).ok_or_else(|| format!("Unknown temp_id '{clean}' in blocked_by_temp_ids"))?;
                        blockers.push(resolved.clone());
                    }
                    for blocker_id in blockers {
                        if !task_exists_in_project(&conn, project_id, &blocker_id) {
                            return Err(format!("Blocker task '{blocker_id}' not found in project"));
                        }
                        if would_create_cycle(&conn, project_id, &blocker_id, blocked_id) {
                            return Err(format!("Dependency cycle detected between '{blocker_id}' and '{blocked_id}'"));
                        }
                        conn.execute(
                            "INSERT OR IGNORE INTO task_dependencies (blocker_id, blocked_id) VALUES (?1, ?2)",
                            params![blocker_id, blocked_id],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                }
                Ok(ids)
            })();
            match result {
                Ok(ids) => {
                    conn.execute_batch("COMMIT").map_err(|e| e.to_string())?;
                    ids
                }
                Err(err) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(err);
                }
            }
        };

        let id_set: HashSet<String> = created_ids.into_iter().collect();
        let all = self.list_tasks(project_id)?;
        Ok(all.into_iter().filter(|t| id_set.contains(&t.id)).collect())
    }

    pub fn update_task(&self, project_id: &str, task_id: &str, patch: &UpdateTaskPatch) -> Result<Option<ProjectTaskRecord>, String> {
        {
            let conn = self.conn.lock();
            let _ = project_name_for_tasks(&conn, project_id)?;
            let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks WHERE id = ?1 AND project_id = ?2");
            let existing = conn.query_row(&sql, params![task_id, project_id], read_task_row).optional().map_err(|e| e.to_string())?;
            let Some(mut cur) = existing else {
                return Ok(None);
            };

            if let Some(ref title) = patch.title {
                let t = title.trim();
                if t.is_empty() {
                    return Err("Task title cannot be empty".into());
                }
                cur.title = t.to_string();
            }
            if let Some(ref desc) = patch.description {
                cur.description = desc.trim().to_string();
            }
            if let Some(ref ac) = patch.acceptance_criteria {
                cur.acceptance_criteria = ac.clone();
            }
            if let Some(ref st) = patch.status {
                cur.status = normalize_enum(Some(st), VALID_STATUSES, &cur.status, "status")?;
            }
            if let Some(ref pr) = patch.priority {
                cur.priority = normalize_enum(Some(pr), VALID_PRIORITIES, &cur.priority, "priority")?;
            }
            if let Some(ref labels) = patch.labels {
                cur.labels = labels.clone();
            }
            if let Some(ref kind) = patch.assignee_kind {
                cur.assignee_kind = normalize_enum(Some(kind), VALID_ASSIGNEE_KINDS, &cur.assignee_kind, "assignee_kind")?;
                if cur.assignee_kind == "none" {
                    cur.assignee_id = None;
                }
            }
            if let Some(ref opt_id) = patch.assignee_id {
                cur.assignee_id = clean_opt_string(opt_id.as_deref());
            }
            if let Some(ref skills) = patch.skills {
                cur.skills = skills.clone();
            }
            if let Some(ref opt_repo) = patch.target_repo {
                cur.target_repo = clean_opt_string(opt_repo.as_deref());
            }
            if let Some(ref opt_branch) = patch.branch_name {
                cur.branch_name = clean_opt_string(opt_branch.as_deref());
            }
            if let Some(pos) = patch.position {
                cur.position = pos;
            }
            let updated_at = now();
            let ac_json = serde_json::to_string(&cur.acceptance_criteria).unwrap_or_else(|_| "[]".into());
            let labels_json = serde_json::to_string(&cur.labels).unwrap_or_else(|_| "[]".into());
            let skills_json = serde_json::to_string(&cur.skills).unwrap_or_else(|_| "[]".into());

            conn.execute(
                "UPDATE tasks SET title = ?1, description = ?2, acceptance_criteria = ?3, status = ?4, priority = ?5, labels = ?6, assignee_kind = ?7, assignee_id = ?8, skills = ?9, target_repo = ?10, branch_name = ?11, position = ?12, updated_at = ?13 WHERE id = ?14 AND project_id = ?15",
                params![
                    cur.title,
                    cur.description,
                    ac_json,
                    cur.status,
                    cur.priority,
                    labels_json,
                    cur.assignee_kind,
                    cur.assignee_id,
                    skills_json,
                    cur.target_repo,
                    cur.branch_name,
                    cur.position,
                    updated_at,
                    task_id,
                    project_id,
                ],
            )
            .map_err(|e| format!("Failed to update task: {e}"))?;
        }

        let all = self.list_tasks(project_id)?;
        Ok(all.into_iter().find(|t| t.id == task_id))
    }

    pub fn delete_task(&self, project_id: &str, task_id: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        let _ = project_name_for_tasks(&conn, project_id)?;
        conn.execute_batch("BEGIN IMMEDIATE").map_err(|e| e.to_string())?;
        let deleted =
            conn.execute("DELETE FROM tasks WHERE id = ?1 AND project_id = ?2", params![task_id, project_id]).map_err(|e| e.to_string())?;
        if deleted > 0 {
            let _ = conn.execute("DELETE FROM task_dependencies WHERE blocker_id = ?1 OR blocked_id = ?1", params![task_id]);
            let _ = conn.execute("DELETE FROM task_comments WHERE task_id = ?1", params![task_id]);
            let _ = conn.execute("DELETE FROM task_runs WHERE task_id = ?1", params![task_id]);
        }
        conn.execute_batch("COMMIT").map_err(|e| e.to_string())?;
        Ok(deleted > 0)
    }

    pub fn add_task_dependency(&self, project_id: &str, blocked_id: &str, blocker_id: &str) -> Result<ProjectTaskRecord, String> {
        {
            let conn = self.conn.lock();
            let _ = project_name_for_tasks(&conn, project_id)?;
            if !task_exists_in_project(&conn, project_id, blocked_id) {
                return Err(format!("Task '{blocked_id}' not found"));
            }
            if !task_exists_in_project(&conn, project_id, blocker_id) {
                return Err(format!("Blocker task '{blocker_id}' not found"));
            }
            if would_create_cycle(&conn, project_id, blocker_id, blocked_id) {
                return Err(format!("Dependency cycle detected: '{blocker_id}' cannot block '{blocked_id}'"));
            }
            conn.execute(
                "INSERT OR IGNORE INTO task_dependencies (blocker_id, blocked_id) VALUES (?1, ?2)",
                params![blocker_id, blocked_id],
            )
            .map_err(|e| e.to_string())?;
            let _ = conn.execute("UPDATE tasks SET updated_at = ?1 WHERE id = ?2", params![now(), blocked_id]);
        }
        let all = self.list_tasks(project_id)?;
        all.into_iter().find(|t| t.id == blocked_id).ok_or_else(|| format!("Task '{blocked_id}' not found"))
    }

    pub fn remove_task_dependency(&self, project_id: &str, blocked_id: &str, blocker_id: &str) -> Result<ProjectTaskRecord, String> {
        {
            let conn = self.conn.lock();
            let _ = project_name_for_tasks(&conn, project_id)?;
            if !task_exists_in_project(&conn, project_id, blocked_id) {
                return Err(format!("Task '{blocked_id}' not found"));
            }
            conn.execute("DELETE FROM task_dependencies WHERE blocker_id = ?1 AND blocked_id = ?2", params![blocker_id, blocked_id])
                .map_err(|e| e.to_string())?;
            let _ = conn.execute("UPDATE tasks SET updated_at = ?1 WHERE id = ?2", params![now(), blocked_id]);
        }
        let all = self.list_tasks(project_id)?;
        all.into_iter().find(|t| t.id == blocked_id).ok_or_else(|| format!("Task '{blocked_id}' not found"))
    }

    pub fn add_task_comment(
        &self,
        project_id: &str,
        task_id: &str,
        author_kind: &str,
        author_name: &str,
        body: &str,
    ) -> Result<TaskCommentRecord, String> {
        let body = body.trim();
        if body.is_empty() {
            return Err("Comment body is required".into());
        }
        let kind = match author_kind.trim() {
            "agent" => "agent",
            "system" => "system",
            _ => "user",
        };
        let conn = self.conn.lock();
        let _ = project_name_for_tasks(&conn, project_id)?;
        if !task_exists_in_project(&conn, project_id, task_id) {
            return Err(format!("Task '{task_id}' not found"));
        }
        let id = format!("tcm_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let created_at = now();
        conn.execute(
            "INSERT INTO task_comments (id, task_id, author_kind, author_name, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, task_id, kind, author_name.trim(), body, created_at],
        )
        .map_err(|e| format!("Failed to add comment: {e}"))?;
        let _ = conn.execute("UPDATE tasks SET updated_at = ?1 WHERE id = ?2", params![created_at, task_id]);

        Ok(TaskCommentRecord {
            id,
            task_id: task_id.to_string(),
            author_kind: kind.to_string(),
            author_name: author_name.trim().to_string(),
            body: body.to_string(),
            created_at,
        })
    }

    // ---- Ticket Runs, GitHub Sync & Footprint Export (#37, #39, #40) ----

    pub fn count_active_task_runs(&self, project_id: &str) -> usize {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 AND active_run_id IS NOT NULL AND active_run_id != ''",
            params![project_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as usize
    }

    pub fn start_task_run(
        &self,
        project_id: &str,
        task_id: &str,
        run_id: &str,
        session_id: &str,
    ) -> Result<(ProjectTaskRecord, String), String> {
        let task_run_id = format!("trn_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        {
            let conn = self.conn.lock();
            let _ = project_name_for_tasks(&conn, project_id)?;
            if !task_exists_in_project(&conn, project_id, task_id) {
                return Err(format!("Task '{task_id}' not found"));
            }
            let ts = now();
            conn.execute_batch("BEGIN IMMEDIATE").map_err(|e| e.to_string())?;
            let res = (|| -> Result<(), String> {
                conn.execute(
                    "UPDATE tasks SET status = 'in_progress', active_run_id = ?1, session_id = ?2, updated_at = ?3 WHERE id = ?4 AND project_id = ?5",
                    params![run_id, session_id, ts, task_id, project_id],
                )
                .map_err(|e| e.to_string())?;
                conn.execute(
                    "INSERT INTO task_runs (id, task_id, run_id, session_id, started_at, outcome, summary, tokens, cost_usd)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'running', '', 0, 0)",
                    params![task_run_id, task_id, run_id, session_id, ts],
                )
                .map_err(|e| e.to_string())?;
                Ok(())
            })();
            match res {
                Ok(()) => conn.execute_batch("COMMIT").map_err(|e| e.to_string())?,
                Err(err) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(err);
                }
            }
        }
        let all = self.list_tasks(project_id)?;
        let task = all.into_iter().find(|t| t.id == task_id).ok_or_else(|| format!("Task '{task_id}' not found"))?;
        Ok((task, task_run_id))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_task_run(
        &self,
        project_id: &str,
        task_id: &str,
        task_run_id: &str,
        outcome: &str,
        summary: &str,
        tokens: i64,
        cost_usd: f64,
        next_status: &str,
    ) -> Result<ProjectTaskRecord, String> {
        let status = normalize_enum(Some(next_status), VALID_STATUSES, "in_review", "status")?;
        {
            let conn = self.conn.lock();
            let ts = now();
            let _ = conn.execute(
                "UPDATE task_runs SET finished_at = ?1, outcome = ?2, summary = ?3, tokens = ?4, cost_usd = ?5 WHERE id = ?6",
                params![ts, outcome, summary, tokens, cost_usd, task_run_id],
            );
            let _ = conn.execute(
                "UPDATE tasks SET status = ?1, active_run_id = NULL, updated_at = ?2 WHERE id = ?3 AND project_id = ?4",
                params![status, ts, task_id, project_id],
            );
        }
        let all = self.list_tasks(project_id)?;
        all.into_iter().find(|t| t.id == task_id).ok_or_else(|| format!("Task '{task_id}' not found"))
    }

    /// Clears any `active_run_id` and `task_runs` left in `'running'` state after a gateway restart.
    pub fn reset_orphaned_task_runs(&self) -> usize {
        let conn = self.conn.lock();
        let ts = now();
        let _ = conn.execute(
            "UPDATE task_runs SET finished_at = ?1, outcome = 'cancelled', summary = 'Interrupted by gateway restart' WHERE outcome = 'running'",
            params![ts],
        );
        conn.execute(
            "UPDATE tasks SET active_run_id = NULL, updated_at = ?1 WHERE active_run_id IS NOT NULL AND active_run_id != ''",
            params![ts],
        )
        .unwrap_or(0)
    }

    /// Cancels a task's active run in SQLite and returns `(updated_task, previous_run_id)`.
    pub fn cancel_task_run(&self, project_id: &str, task_id: &str, reason: &str) -> Result<(ProjectTaskRecord, Option<String>), String> {
        let prev_run_id: Option<String> = {
            let conn = self.conn.lock();
            let _ = project_name_for_tasks(&conn, project_id)?;
            if !task_exists_in_project(&conn, project_id, task_id) {
                return Err(format!("Task '{task_id}' not found"));
            }
            let current: Option<String> = conn
                .query_row("SELECT active_run_id FROM tasks WHERE id = ?1 AND project_id = ?2", params![task_id, project_id], |r| {
                    r.get::<_, Option<String>>(0)
                })
                .ok()
                .flatten()
                .filter(|s| !s.trim().is_empty());
            let ts = now();
            let _ = conn.execute(
                "UPDATE task_runs SET finished_at = ?1, outcome = 'cancelled', summary = ?2 WHERE task_id = ?3 AND outcome = 'running'",
                params![ts, reason, task_id],
            );
            let _ = conn.execute(
                "UPDATE tasks SET active_run_id = NULL, updated_at = ?1 WHERE id = ?2 AND project_id = ?3",
                params![ts, task_id, project_id],
            );
            current
        };
        let all = self.list_tasks(project_id)?;
        let task = all.into_iter().find(|t| t.id == task_id).ok_or_else(|| format!("Task '{task_id}' not found"))?;
        Ok((task, prev_run_id))
    }

    pub fn set_task_github_link(&self, project_id: &str, task_id: &str, repo: &str, issue_number: i64) -> Result<(), String> {
        let conn = self.conn.lock();
        let ts = now();
        conn.execute(
            "UPDATE tasks SET github_repo = ?1, github_issue_number = ?2, github_synced_at = ?3, updated_at = ?3 WHERE id = ?4 AND project_id = ?5",
            params![repo, issue_number, ts, task_id, project_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn find_task_by_github_issue(&self, project_id: &str, repo: &str, issue_number: i64) -> Option<ProjectTaskRecord> {
        let tasks = self.list_tasks(project_id).ok()?;
        tasks.into_iter().find(|t| t.github_repo.as_deref() == Some(repo) && t.github_issue_number == Some(issue_number))
    }

    /// Deterministically exports all tasks in `project_id` as Markdown files under
    /// `<project_root>/.eay/tasks/<KEY>-<slug>.md` and removes stale task files.
    pub fn export_tasks_to_footprint(&self, project_id: &str, project_root: &str) -> Result<serde_json::Value, String> {
        let root = std::path::Path::new(project_root).canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
        let tasks_dir = root.join(".eay").join("tasks");
        std::fs::create_dir_all(&tasks_dir).map_err(|e| format!("Failed to create .eay/tasks: {e}"))?;

        let tasks = self.list_tasks(project_id)?;
        let key_by_id: HashMap<String, String> = tasks.iter().map(|t| (t.id.clone(), t.key.clone())).collect();
        let mut written_files: HashSet<String> = HashSet::new();

        for task in &tasks {
            let slug: String = task
                .title
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .split('-')
                .filter(|s| !s.is_empty())
                .take(6)
                .collect::<Vec<_>>()
                .join("-");
            let filename = if slug.is_empty() { format!("{}.md", task.key) } else { format!("{}-{slug}.md", task.key) };

            let blockers: Vec<String> =
                task.blocked_by.iter().map(|bid| key_by_id.get(bid).cloned().unwrap_or_else(|| bid.clone())).collect();
            let assignee = match (&task.assignee_kind[..], &task.assignee_id) {
                ("none", _) => "unassigned".to_string(),
                (kind, Some(id)) => format!("{kind}:{id}"),
                (kind, None) => kind.to_string(),
            };
            let gh_line = match (&task.github_repo, task.github_issue_number) {
                (Some(r), Some(n)) => format!("github_issue: {r}#{n}\n"),
                _ => String::new(),
            };

            let mut md = format!(
                "---\nid: {}\nkey: {}\nstatus: {}\npriority: {}\nassignee: {}\nblocked_by: [{}]\n{gh_line}---\n\n# {}: {}\n\n",
                task.id,
                task.key,
                task.status,
                task.priority,
                assignee,
                blockers.join(", "),
                task.key,
                task.title,
            );
            if !task.description.is_empty() {
                md.push_str(&task.description);
                md.push_str("\n\n");
            }
            if !task.acceptance_criteria.is_empty() {
                md.push_str("## Acceptance Criteria\n\n");
                for ac in &task.acceptance_criteria {
                    md.push_str(&format!("- [{}] {}\n", if ac.done { "x" } else { " " }, ac.text));
                }
            }

            let target = tasks_dir.join(&filename);
            std::fs::write(&target, md).map_err(|e| format!("Failed to write {filename}: {e}"))?;
            written_files.insert(filename);
        }

        // Remove stale .md files for deleted/renamed tasks inside .eay/tasks/
        let mut removed = 0usize;
        if let Ok(entries) = std::fs::read_dir(&tasks_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if !written_files.contains(name) && std::fs::remove_file(&path).is_ok() {
                            removed += 1;
                        }
                    }
                }
            }
        }

        Ok(serde_json::json!({
            "exported": written_files.len(),
            "removed": removed,
            "dir": ".eay/tasks",
        }))
    }
}

// ---- Built-in `eay_tasks` Agent Tools (#36) --------------------------------

pub const TASKS_SERVER: &str = "eay_tasks";

/// Built-in `eay_tasks` tools exposed automatically for project-scoped agent runs.
/// Read tools (`list_tasks`, `get_task`) are marked read-only; write tools respect `tool_policy`.
pub fn task_tools() -> (Vec<serde_json::Value>, crate::mcp::McpToolIndex) {
    use serde_json::json;
    let mut index = crate::mcp::McpToolIndex::default();
    let list_name = index.insert_with(TASKS_SERVER, "list_tasks", true);
    let get_name = index.insert_with(TASKS_SERVER, "get_task", true);
    let create_name = index.insert_with(TASKS_SERVER, "create_task", false);
    let update_name = index.insert_with(TASKS_SERVER, "update_task", false);
    let link_name = index.insert_with(TASKS_SERVER, "link_blocker", false);
    let comment_name = index.insert_with(TASKS_SERVER, "add_comment", false);

    let defs = vec![
        json!({
            "type": "function",
            "function": {
                "name": list_name,
                "description": "List tasks/tickets in the current project, including status, priority, assignee, blockers, and whether each task is blocked.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "frontier": { "type": "boolean", "description": "If true, return only ready & unblocked tasks." },
                        "status": { "type": "string", "description": "Optional status filter (backlog, ready, in_progress, in_review, done, cancelled)." }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": get_name,
                "description": "Fetch full details of a project task by id, including acceptance criteria, comments, and run history.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string", "description": "Task id (e.g. tsk_...)" }
                    },
                    "required": ["task_id"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": create_name,
                "description": "Create a new task/ticket in the current project.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "description": { "type": "string" },
                        "status": { "type": "string", "enum": ["backlog", "ready", "in_progress", "in_review", "done", "cancelled"] },
                        "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                        "labels": { "type": "array", "items": { "type": "string" } },
                        "assignee_kind": { "type": "string", "enum": ["none", "agent", "team", "model"] },
                        "assignee_id": { "type": "string" },
                        "skills": { "type": "array", "items": { "type": "string" } },
                        "blocked_by": { "type": "array", "items": { "type": "string" } },
                        "acceptance_criteria": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "text": { "type": "string" },
                                    "done": { "type": "boolean" }
                                },
                                "required": ["id", "text"]
                            }
                        }
                    },
                    "required": ["title"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": update_name,
                "description": "Update an existing project task (status, title, description, acceptance criteria checkboxes, priority, or assignee).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "title": { "type": "string" },
                        "description": { "type": "string" },
                        "status": { "type": "string", "enum": ["backlog", "ready", "in_progress", "in_review", "done", "cancelled"] },
                        "priority": { "type": "string", "enum": ["urgent", "high", "medium", "low"] },
                        "acceptance_criteria": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "text": { "type": "string" },
                                    "done": { "type": "boolean" }
                                },
                                "required": ["id", "text"]
                            }
                        }
                    },
                    "required": ["task_id"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": link_name,
                "description": "Declare that blocker_id blocks blocked_id (cycle-checked).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "blocker_id": { "type": "string" },
                        "blocked_id": { "type": "string" }
                    },
                    "required": ["blocker_id", "blocked_id"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": comment_name,
                "description": "Add a progress note or review comment to a project task.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "body": { "type": "string" }
                    },
                    "required": ["task_id", "body"]
                }
            }
        }),
    ];
    (defs, index)
}

pub fn call_task_tool(
    store: &GatewayStore,
    activity: &crate::engine::ActivityHub,
    project_id: &str,
    tool_name: &str,
    args: &serde_json::Value,
    agent_name: Option<&str>,
) -> String {
    match tool_name {
        "list_tasks" => {
            let frontier = args["frontier"].as_bool().unwrap_or(false);
            let res = if frontier { store.list_frontier_tasks(project_id) } else { store.list_tasks(project_id) };
            match res {
                Ok(mut tasks) => {
                    if let Some(st) = args["status"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        let wanted = st.to_ascii_lowercase();
                        tasks.retain(|t| t.status == wanted);
                    }
                    serde_json::to_string_pretty(&serde_json::json!({ "tasks": tasks })).unwrap_or_else(|_| "[]".into())
                }
                Err(e) => format!("Error listing tasks: {e}"),
            }
        }
        "get_task" => {
            let tid = args["task_id"].as_str().unwrap_or("").trim();
            match store.get_task_detail(project_id, tid) {
                Ok(Some(detail)) => serde_json::to_string_pretty(&detail).unwrap_or_else(|_| "{}".into()),
                Ok(None) => format!("Task '{tid}' not found"),
                Err(e) => format!("Error reading task: {e}"),
            }
        }
        "create_task" => {
            let mut input: CreateTaskInput = match serde_json::from_value(args.clone()) {
                Ok(v) => v,
                Err(e) => return format!("Invalid create_task arguments: {e}"),
            };
            input.created_by = Some("agent".into());
            match store.create_task(project_id, &input) {
                Ok(task) => {
                    activity.emit_phase(
                        project_id,
                        None,
                        Some("tasks"),
                        "task_created",
                        format!("Agent created {} — {}", task.key, task.title),
                        Some(&task.id),
                        None,
                    );
                    serde_json::to_string_pretty(&task).unwrap_or_else(|_| "{}".into())
                }
                Err(e) => format!("Error creating task: {e}"),
            }
        }
        "update_task" => {
            let tid = args["task_id"].as_str().unwrap_or("").trim();
            let patch: UpdateTaskPatch = match serde_json::from_value(args.clone()) {
                Ok(v) => v,
                Err(e) => return format!("Invalid update_task arguments: {e}"),
            };
            match store.update_task(project_id, tid, &patch) {
                Ok(Some(task)) => {
                    activity.emit_phase(
                        project_id,
                        None,
                        Some("tasks"),
                        "task_updated",
                        format!("Agent updated {} ({})", task.key, task.status),
                        Some(&task.id),
                        None,
                    );
                    serde_json::to_string_pretty(&task).unwrap_or_else(|_| "{}".into())
                }
                Ok(None) => format!("Task '{tid}' not found"),
                Err(e) => format!("Error updating task: {e}"),
            }
        }
        "link_blocker" => {
            let blocker = args["blocker_id"].as_str().unwrap_or("").trim();
            let blocked = args["blocked_id"].as_str().unwrap_or("").trim();
            match store.add_task_dependency(project_id, blocked, blocker) {
                Ok(task) => {
                    activity.emit_phase(
                        project_id,
                        None,
                        Some("tasks"),
                        "task_updated",
                        format!("Linked blocker on {}", task.key),
                        Some(&task.id),
                        None,
                    );
                    serde_json::to_string_pretty(&task).unwrap_or_else(|_| "{}".into())
                }
                Err(e) => format!("Error linking blocker: {e}"),
            }
        }
        "add_comment" => {
            let tid = args["task_id"].as_str().unwrap_or("").trim();
            let body = args["body"].as_str().unwrap_or("");
            match store.add_task_comment(project_id, tid, "agent", agent_name.unwrap_or("agent"), body) {
                Ok(cmt) => {
                    activity.emit_phase(
                        project_id,
                        None,
                        Some("tasks"),
                        "task_updated",
                        format!("Agent commented on {tid}"),
                        Some(tid),
                        None,
                    );
                    serde_json::to_string_pretty(&cmt).unwrap_or_else(|_| "{}".into())
                }
                Err(e) => format!("Error adding comment: {e}"),
            }
        }
        other => format!("Unknown eay_tasks tool: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_store_with_project() -> (GatewayStore, String) {
        let dir = std::env::temp_dir().join(format!("eay-tasks-test-{}", uuid::Uuid::new_v4().simple()));
        let store = GatewayStore::new(&dir).expect("open store");
        let project = store.save_project(None, "Eay Core", "", &json!({}), None).expect("create project");
        (store, project.id)
    }

    #[test]
    fn crud_monotonic_keys_and_frontier_unblocking() {
        let (store, pid) = test_store_with_project();

        let t1 = store
            .create_task(
                &pid,
                &CreateTaskInput {
                    title: "Schema & Store".into(),
                    status: Some("ready".into()),
                    priority: Some("high".into()),
                    ..Default::default()
                },
            )
            .expect("create t1");
        assert_eq!(t1.key, "EAYC-1");
        assert!(!t1.is_blocked);

        let t2 = store
            .create_task(
                &pid,
                &CreateTaskInput {
                    title: "HTTP API".into(),
                    status: Some("ready".into()),
                    blocked_by: vec![t1.id.clone()],
                    ..Default::default()
                },
            )
            .expect("create t2");
        assert_eq!(t2.key, "EAYC-2");
        assert!(t2.is_blocked);
        assert_eq!(t2.blocked_by, vec![t1.id.clone()]);

        // Only t1 is in the unblocked frontier
        let frontier = store.list_frontier_tasks(&pid).expect("frontier");
        assert_eq!(frontier.len(), 1);
        assert_eq!(frontier[0].id, t1.id);

        // Completing t1 unblocks t2
        store.update_task(&pid, &t1.id, &UpdateTaskPatch { status: Some("done".into()), ..Default::default() }).expect("mark t1 done");
        let frontier_after = store.list_frontier_tasks(&pid).expect("frontier after");
        assert_eq!(frontier_after.len(), 1);
        assert_eq!(frontier_after[0].id, t2.id);
    }

    #[test]
    fn rejects_direct_and_transitive_cycles() {
        let (store, pid) = test_store_with_project();
        let a = store.create_task(&pid, &CreateTaskInput { title: "A".into(), ..Default::default() }).expect("A");
        let b = store
            .create_task(&pid, &CreateTaskInput { title: "B".into(), blocked_by: vec![a.id.clone()], ..Default::default() })
            .expect("B");
        let c = store
            .create_task(&pid, &CreateTaskInput { title: "C".into(), blocked_by: vec![b.id.clone()], ..Default::default() })
            .expect("C");

        // Self-cycle rejected
        assert!(store.add_task_dependency(&pid, &a.id, &a.id).is_err());
        // Direct cycle B -> A when A -> B exists
        assert!(store.add_task_dependency(&pid, &a.id, &b.id).is_err());
        // Transitive 3-node cycle C -> A when A -> B -> C exists
        assert!(store.add_task_dependency(&pid, &a.id, &c.id).is_err());
    }

    #[test]
    fn batch_create_resolves_temp_ids_and_rolls_back_on_cycle() {
        let (store, pid) = test_store_with_project();

        let created = store
            .create_tasks_batch(
                &pid,
                &[
                    CreateTaskInput {
                        temp_id: Some("slice-1".into()),
                        title: "Slice 1".into(),
                        status: Some("ready".into()),
                        ..Default::default()
                    },
                    CreateTaskInput {
                        temp_id: Some("slice-2".into()),
                        title: "Slice 2".into(),
                        status: Some("ready".into()),
                        blocked_by_temp_ids: vec!["slice-1".into()],
                        ..Default::default()
                    },
                ],
            )
            .expect("batch create");
        assert_eq!(created.len(), 2);
        assert!(!created[0].is_blocked);
        assert!(created[1].is_blocked);
        assert_eq!(created[1].blocked_by, vec![created[0].id.clone()]);

        // Cyclic batch must roll back atomically (leaving count at 2)
        let cyclic = store.create_tasks_batch(
            &pid,
            &[
                CreateTaskInput {
                    temp_id: Some("x".into()),
                    title: "X".into(),
                    blocked_by_temp_ids: vec!["y".into()],
                    ..Default::default()
                },
                CreateTaskInput {
                    temp_id: Some("y".into()),
                    title: "Y".into(),
                    blocked_by_temp_ids: vec!["x".into()],
                    ..Default::default()
                },
            ],
        );
        assert!(cyclic.is_err());
        assert_eq!(store.list_tasks(&pid).expect("list").len(), 2);
    }

    #[test]
    fn task_tools_and_footprint_export_work() {
        let (store, pid) = test_store_with_project();
        let activity = crate::engine::ActivityHub::default();

        // Agent creates a task via built-in eay_tasks tool
        let created_json = call_task_tool(
            &store,
            &activity,
            &pid,
            "create_task",
            &serde_json::json!({
                "title": "Implement OAuth refresh",
                "description": "Handle token expiry cleanly",
                "status": "ready",
                "priority": "high",
                "labels": ["auth", "backend"],
                "acceptance_criteria": [
                    { "id": "ac1", "text": "Retries on 401", "done": false },
                    { "id": "ac2", "text": "Logs refresh metrics", "done": false }
                ]
            }),
            Some("test-agent"),
        );
        assert!(created_json.contains("Implement OAuth refresh"));

        let list_json =
            call_task_tool(&store, &activity, &pid, "list_tasks", &serde_json::json!({ "frontier_only": true }), Some("test-agent"));
        assert!(list_json.contains("EAYC-1"));

        let tasks = store.list_tasks(&pid).expect("list");
        let t1 = &tasks[0];

        // Start & finish a run
        let (running, run_row_id) = store.start_task_run(&pid, &t1.id, "run_test_1", "sess_test_1").expect("start run");
        assert_eq!(running.status, "in_progress");
        assert_eq!(running.active_run_id.as_deref(), Some("run_test_1"));
        assert_eq!(store.count_active_task_runs(&pid), 1);

        store.finish_task_run(&pid, &t1.id, &run_row_id, "in_review", "All tests pass", 1200, 0.02, "in_review").expect("finish run");
        let after = store.get_task_detail(&pid, &t1.id).expect("get").expect("some");
        assert_eq!(after.task.status, "in_review");
        assert!(after.task.active_run_id.is_none());
        assert_eq!(after.runs.len(), 1);
        assert_eq!(after.runs[0].outcome, "in_review");

        // Export deterministic Markdown footprint
        let tmp = tempfile::tempdir().expect("tempdir");
        let stale_dir = tmp.path().join(".eay").join("tasks");
        std::fs::create_dir_all(&stale_dir).expect("mkdir");
        std::fs::write(stale_dir.join("STALE-999-old.md"), "old").expect("write stale");

        let exported = store.export_tasks_to_footprint(&pid, tmp.path().to_str().expect("path")).expect("export");
        assert_eq!(exported["exported"], 1);
        assert_eq!(exported["removed"], 1);
        assert!(!stale_dir.join("STALE-999-old.md").exists());
        let exported_file = stale_dir.join("EAYC-1-implement-oauth-refresh.md");
        let md = std::fs::read_to_string(&exported_file).expect("read exported md");
        assert!(md.contains("key: EAYC-1"));
        assert!(md.contains("status: in_review"));
        assert!(md.contains("- [ ] Retries on 401"));
    }
}
