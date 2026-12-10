use super::super::{now, query_rows, GatewayStore};
use super::*;
use rusqlite::{params, OptionalExtension};
use std::collections::{HashMap, HashSet};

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
}
