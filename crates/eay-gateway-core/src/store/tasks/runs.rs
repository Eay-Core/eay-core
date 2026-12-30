use super::super::{now, GatewayStore};
use super::*;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

/// Tokens and cost of the requests a `task_runs` row made so far, subagents included.
const SET_RUN_USAGE: &str = "tokens = (SELECT COALESCE(SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)),0) FROM usage WHERE ts >= task_runs.started_at AND run = task_runs.run_id),
     cost_usd = (SELECT COALESCE(SUM(cost),0) FROM usage WHERE ts >= task_runs.started_at AND run = task_runs.run_id)";

impl GatewayStore {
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

    pub fn finish_task_run(
        &self,
        project_id: &str,
        task_id: &str,
        task_run_id: &str,
        outcome: &str,
        summary: &str,
        next_status: &str,
    ) -> Result<ProjectTaskRecord, String> {
        let status = normalize_enum(Some(next_status), VALID_STATUSES, "in_review", "status")?;
        {
            let conn = self.conn.lock();
            let ts = now();
            let _ = conn.execute(
                &format!("UPDATE task_runs SET finished_at = ?1, outcome = ?2, summary = ?3, {SET_RUN_USAGE} WHERE id = ?4"),
                params![ts, outcome, summary, task_run_id],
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
            &format!("UPDATE task_runs SET finished_at = ?1, outcome = 'cancelled', summary = 'Interrupted by gateway restart', {SET_RUN_USAGE} WHERE outcome = 'running'"),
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
                &format!("UPDATE task_runs SET finished_at = ?1, outcome = 'cancelled', summary = ?2, {SET_RUN_USAGE} WHERE task_id = ?3 AND outcome = 'running'"),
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
