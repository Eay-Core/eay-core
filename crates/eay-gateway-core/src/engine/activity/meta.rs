use super::*;
use serde_json::Value;

pub(super) fn line_count(s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        s.lines().count().max(1)
    }
}

/// Extracts structured IDE-style metadata (`action`, `file`, `lines`, `+added -removed`, `command`)
/// from a tool call name and its JSON arguments.
pub(super) fn build_compact_diff(old: &str, new: &str, max_chars: usize) -> Option<String> {
    if old.is_empty() && new.is_empty() {
        return None;
    }
    let mut out = String::new();
    for line in old.lines().take(24) {
        if out.len() + line.len() + 3 > max_chars {
            out.push_str("…\n");
            break;
        }
        out.push_str("- ");
        out.push_str(line);
        out.push('\n');
    }
    for line in new.lines().take(24) {
        if out.len() + line.len() + 3 > max_chars {
            out.push_str("…\n");
            break;
        }
        out.push_str("+ ");
        out.push_str(line);
        out.push('\n');
    }
    let trimmed = out.trim_end().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub fn build_tool_activity_meta(tool_name: &str, args: &Value) -> (ActivityMeta, String) {
    let short_name = crate::mcp::parse_tool_name(tool_name).map(|(_, t)| t).unwrap_or(tool_name);
    let lower = short_name.to_ascii_lowercase();

    if lower == "update_steps" {
        let steps: Vec<PlanStep> = args["steps"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let title = item["title"].as_str()?.trim();
                        if title.is_empty() {
                            return None;
                        }
                        let status = item["status"].as_str().unwrap_or("pending").to_string();
                        Some(PlanStep { title: title.to_string(), status })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let done_count = steps.iter().filter(|s| s.status == "done").count();
        let msg = format!("Plan updated ({done_count}/{} steps)", steps.len());
        let meta = ActivityMeta { action: Some("Plan".to_string()), steps: Some(steps), ..Default::default() };
        return (meta, msg);
    }

    let action = if lower == "web_search" {
        "Searched Web"
    } else if lower == "web_fetch" {
        "Fetched"
    } else if lower.contains("read") || lower.contains("view") || lower.contains("get_file") || lower.contains("cat") {
        "Analyzed"
    } else if lower.contains("write") || lower.contains("create") {
        "Created"
    } else if lower.contains("edit") || lower.contains("replace") || lower.contains("patch") || lower.contains("modify") {
        "Edited"
    } else if lower.contains("move") || lower.contains("rename") {
        "Renamed"
    } else if lower.contains("delete") || lower.contains("remove") {
        "Deleted"
    } else if lower.contains("search") || lower.contains("grep") || lower.contains("find") || lower.contains("list") {
        "Searched"
    } else if lower.contains("run") || lower.contains("exec") || lower.contains("bash") || lower.contains("shell") {
        "Ran"
    } else {
        "Called"
    };

    let raw_path = if action == "Renamed" {
        args.get("to").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from)
    } else {
        ["path", "file_path", "file", "Path", "target_file", "filename"]
            .iter()
            .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
            .map(String::from)
    };

    let from_path =
        if action == "Renamed" { args.get("from").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from) } else { None };

    let file = raw_path.as_deref().map(|p| p.rsplit('/').next().unwrap_or(p).to_string());

    let start = args["start_line"].as_u64().or_else(|| args["StartLine"].as_u64()).or_else(|| args["offset"].as_u64());
    let end = args["end_line"].as_u64().or_else(|| args["EndLine"].as_u64());
    let lines = match (start, end) {
        (Some(s), Some(e)) => Some(format!("L{s}-{e}")),
        (Some(s), None) => Some(format!("L{s}")),
        _ => None,
    };

    let (added, removed, diff) = if action == "Created" {
        let c = args["content"].as_str().or_else(|| args["Content"].as_str()).unwrap_or("");
        (Some(line_count(c)), Some(0), build_compact_diff("", c, 1400))
    } else if action == "Edited" {
        if let Some(edits) = args["edits"].as_array() {
            let mut a = 0;
            let mut r = 0;
            let mut first_diff = None;
            for e in edits {
                let old_t = e["oldText"].as_str().or_else(|| e["old_string"].as_str()).unwrap_or("");
                let new_t = e["newText"].as_str().or_else(|| e["new_string"].as_str()).unwrap_or("");
                r += line_count(old_t);
                a += line_count(new_t);
                if first_diff.is_none() {
                    first_diff = build_compact_diff(old_t, new_t, 1400);
                }
            }
            (Some(a), Some(r), first_diff)
        } else {
            let old = args["old_string"].as_str().or_else(|| args["Target"].as_str()).or_else(|| args["oldText"].as_str()).unwrap_or("");
            let new =
                args["new_string"].as_str().or_else(|| args["Replacement"].as_str()).or_else(|| args["newText"].as_str()).unwrap_or("");
            (Some(line_count(new)), Some(line_count(old)), build_compact_diff(old, new, 1400))
        }
    } else {
        (None, None, None)
    };

    let command = ["command", "CommandLine", "cmd", "query", "pattern", "url"]
        .iter()
        .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut msg = action.to_string();
    if let Some(ref f) = file {
        msg.push(' ');
        msg.push_str(f);
    } else if let Some(ref cmd) = command {
        msg.push(' ');
        msg.push_str(&cmd.chars().take(60).collect::<String>());
    } else {
        msg.push_str(&format!(" `{short_name}`"));
    }
    if let Some(ref l) = lines {
        msg.push_str(&format!(" #{l}"));
    }
    if let (Some(a), Some(r)) = (added, removed) {
        msg.push_str(&format!(" +{a} -{r}"));
    }

    let meta = ActivityMeta {
        action: Some(action.to_string()),
        file,
        path: raw_path,
        from_path,
        lines,
        added,
        removed,
        command,
        diff,
        output_preview: None,
        steps: None,
        duration_ms: None,
        ui: None,
    };
    (meta, msg)
}
