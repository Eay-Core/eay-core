use super::super::GatewayStore;
use super::*;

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
