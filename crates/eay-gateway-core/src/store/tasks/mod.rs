//! Project-scoped Tasks & Tickets store with cycle-safe DAG blocking edges,
//! monotonic project keys (`EAY-1`, `EAY-2`, ...), comments, and run history.

use super::{now, query_rows};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

mod crud;
mod runs;
mod tools;
pub use tools::*;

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

#[cfg(test)]
mod tests;
