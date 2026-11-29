//! Project footprint engine: persists human-readable and replayable session archives,
//! auto-scaffolds repository rules (`.eay/rules.md`), project config (`.eay/config.json`),
//! and keeps local `.eay/` folder in sync with the central SQLite engine.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EAY_DIR: &str = ".eay";
pub const SESSIONS_SUBDIR: &str = "sessions";
pub const RULES_FILE: &str = "rules.md";
pub const MEMORY_FILE: &str = "memory.md";
pub const CONFIG_FILE: &str = "config.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FootprintInfo {
    pub exists: bool,
    pub path: String,
    pub has_rules: bool,
    pub rules_bytes: u64,
    pub has_memory: bool,
    pub memory_bytes: u64,
    pub sessions_count: usize,
    pub sessions: Vec<DiskSessionSummary>,
    pub gitignore_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSessionSummary {
    pub id: String,
    pub title: Option<String>,
    pub message_count: usize,
    pub markdown_file: String,
    pub json_file: String,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectFootprintConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_team: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_skills: Vec<String>,
}

/// Ensures `.eay/`, `.eay/sessions/`, `.eay/rules.md`, `.eay/config.json`, and `.gitignore` exist in `root`.
pub fn ensure_project_footprint(root: &Path, project_name: &str) -> Result<FootprintInfo, String> {
    if !root.is_dir() {
        return Err(format!("Project root is not a valid directory: {}", root.display()));
    }

    let eay_path = root.join(EAY_DIR);
    let sessions_path = eay_path.join(SESSIONS_SUBDIR);

    fs::create_dir_all(&sessions_path).map_err(|e| format!("Failed to create .eay/sessions: {e}"))?;

    // Create default rules.md if missing
    let rules_path = eay_path.join(RULES_FILE);
    if !rules_path.exists() {
        let default_rules = format!(
            "# Project Rules & Guidelines: {project_name}\n\n\
            This file is automatically injected into agent context by eay-gateway and eay-workspace.\n\
            Add project-specific architecture rules, coding standards, testing instructions, and forbidden patterns below.\n\n\
            ## Guidelines\n\
            - Write concise, well-documented code with tests where applicable.\n\
            - Always verify changes before marking tasks complete.\n"
        );
        let _ = fs::write(&rules_path, default_rules);
    }

    // Create default config.json if missing
    let config_path = eay_path.join(CONFIG_FILE);
    if !config_path.exists() {
        let cfg = ProjectFootprintConfig {
            project_name: Some(project_name.to_string()),
            default_model: None,
            default_team: None,
            default_skills: Vec::new(),
        };
        if let Ok(json_str) = serde_json::to_string_pretty(&cfg) {
            let _ = fs::write(&config_path, json_str);
        }
    }

    // Ensure .gitignore ignores .eay/sessions/ by default so human chats don't pollute git
    let _gitignore_ok = ensure_gitignore_entry(root, ".eay/sessions/");

    Ok(get_footprint_info(root))
}

/// Inspects current `.eay/` directory inside `root`.
pub fn get_footprint_info(root: &Path) -> FootprintInfo {
    let eay_path = root.join(EAY_DIR);
    if !eay_path.is_dir() {
        return FootprintInfo {
            exists: false,
            path: eay_path.to_string_lossy().to_string(),
            has_rules: false,
            rules_bytes: 0,
            has_memory: false,
            memory_bytes: 0,
            sessions_count: 0,
            sessions: Vec::new(),
            gitignore_configured: false,
        };
    }

    let rules_path = eay_path.join(RULES_FILE);
    let (has_rules, rules_bytes) = match fs::metadata(&rules_path) {
        Ok(meta) => (meta.is_file(), meta.len()),
        Err(_) => (false, 0),
    };

    let memory_path = eay_path.join(MEMORY_FILE);
    let (has_memory, memory_bytes) = match fs::metadata(&memory_path) {
        Ok(meta) => (meta.is_file() && meta.len() > 0, meta.len()),
        Err(_) => (false, 0),
    };

    let sessions = list_disk_sessions(root);
    let gitignore_path = root.join(".gitignore");
    let gitignore_configured = fs::read_to_string(&gitignore_path).map(|s| s.contains(".eay/sessions")).unwrap_or(false);

    FootprintInfo {
        exists: true,
        path: eay_path.to_string_lossy().to_string(),
        has_rules,
        rules_bytes,
        has_memory,
        memory_bytes,
        sessions_count: sessions.len(),
        sessions,
        gitignore_configured,
    }
}

/// Reads `.eay/memory.md` if present and non-empty (clipped to 16,384 chars to stay token-lean).
pub fn load_project_memory(root: &Path) -> Option<String> {
    let path = root.join(EAY_DIR).join(MEMORY_FILE);
    if !path.is_file() {
        return None;
    }
    let content = fs::read_to_string(&path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(16_384).collect())
}

/// Overwrites `.eay/memory.md` with `content`, creating `.eay/` if needed. Returns written byte count.
pub fn save_project_memory(root: &Path, content: &str) -> Result<u64, String> {
    if !root.is_dir() {
        return Err(format!("Project root is not a valid directory: {}", root.display()));
    }
    let eay_path = root.join(EAY_DIR);
    fs::create_dir_all(&eay_path).map_err(|e| format!("Failed to create .eay directory: {e}"))?;
    let mem_path = eay_path.join(MEMORY_FILE);
    fs::write(&mem_path, content).map_err(|e| format!("Failed to write .eay/memory.md: {e}"))?;
    Ok(content.len() as u64)
}

/// Appends a timestamped note to `.eay/memory.md` and returns the updated file content.
pub fn append_project_memory_note(root: &Path, title: Option<&str>, note: &str) -> Result<String, String> {
    let clean_note = note.trim();
    if clean_note.is_empty() {
        return Err("Memory note cannot be empty".into());
    }
    if !root.is_dir() {
        return Err(format!("Project root is not a valid directory: {}", root.display()));
    }
    let eay_path = root.join(EAY_DIR);
    fs::create_dir_all(&eay_path).map_err(|e| format!("Failed to create .eay directory: {e}"))?;
    let mem_path = eay_path.join(MEMORY_FILE);
    let mut existing = fs::read_to_string(&mem_path).unwrap_or_default();
    if existing.trim().is_empty() {
        existing = "# Project Memory\n\nDurable architectural decisions, conventions, and pinned notes automatically injected into agent sessions.\n".to_string();
    }
    if !existing.ends_with('\n') {
        existing.push('\n');
    }
    let date = chrono::Local::now().format("%Y-%m-%d %H:%M");
    let heading =
        title.map(str::trim).filter(|s| !s.is_empty()).map(|t| format!("### {t} ({date})")).unwrap_or_else(|| format!("### Note ({date})"));
    existing.push_str(&format!("\n{heading}\n{clean_note}\n"));
    fs::write(&mem_path, &existing).map_err(|e| format!("Failed to write .eay/memory.md: {e}"))?;
    Ok(existing)
}

/// Reads `.eay/rules.md` if present, falling back to `CLAUDE.md` or `.cursorrules` in `root`.
pub fn load_project_rules(root: &Path) -> Option<String> {
    let candidates = [root.join(EAY_DIR).join(RULES_FILE), root.join("CLAUDE.md"), root.join(".cursorrules")];

    for path in candidates {
        if path.is_file() {
            if let Ok(content) = fs::read_to_string(&path) {
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    None
}

/// Flushes a session's messages to both `.eay/sessions/<sid>.md` and `.eay/sessions/<sid>.json`.
pub fn flush_session_to_disk(
    root: &Path,
    session_id: &str,
    title: Option<&str>,
    team: Option<&str>,
    messages: &[Value],
) -> Result<PathBuf, String> {
    let eay_sessions = root.join(EAY_DIR).join(SESSIONS_SUBDIR);
    if !eay_sessions.exists() {
        fs::create_dir_all(&eay_sessions).map_err(|e| e.to_string())?;
    }

    let clean_sid = sanitize_filename(session_id);
    let md_path = eay_sessions.join(format!("{clean_sid}.md"));
    let json_path = eay_sessions.join(format!("{clean_sid}.json"));

    // 1. Render clean human-readable Markdown transcript
    let markdown_transcript = render_session_markdown(session_id, title, team, messages);
    fs::write(&md_path, markdown_transcript).map_err(|e| format!("Failed to write {}: {e}", md_path.display()))?;

    // 2. Persist JSON data for 1:1 replay / rehydration
    let payload = serde_json::json!({
        "session_id": session_id,
        "title": title,
        "team": team,
        "updated_at": current_timestamp(),
        "messages": messages,
    });
    if let Ok(json_text) = serde_json::to_string_pretty(&payload) {
        let _ = fs::write(&json_path, json_text);
    }

    Ok(md_path)
}

/// Lists all sessions archived under `<root>/.eay/sessions/*.json`.
pub fn list_disk_sessions(root: &Path) -> Vec<DiskSessionSummary> {
    let sessions_dir = root.join(EAY_DIR).join(SESSIONS_SUBDIR);
    let Ok(entries) = fs::read_dir(&sessions_dir) else {
        return Vec::new();
    };

    let mut list = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }

        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            continue;
        };

        let id = val.get("session_id").and_then(Value::as_str).unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }

        let title = val.get("title").and_then(Value::as_str).map(ToString::to_string);
        let updated_at = val.get("updated_at").and_then(Value::as_f64).unwrap_or(0.0);
        let msg_count = val.get("messages").and_then(Value::as_array).map_or(0, |a| a.len());
        let md_name = format!("{}.md", path.file_stem().and_then(|s| s.to_str()).unwrap_or(&id));

        list.push(DiskSessionSummary {
            id,
            title,
            message_count: msg_count,
            markdown_file: md_name,
            json_file: path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string(),
            updated_at,
        });
    }

    list.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
    list
}

/// Converts conversation turns into a clean markdown document.
fn render_session_markdown(session_id: &str, title: Option<&str>, team: Option<&str>, messages: &[Value]) -> String {
    let title_display = title.filter(|t| !t.trim().is_empty()).unwrap_or(session_id);
    let mut out = format!("# Session: {title_display}\n\n");
    out.push_str(&format!("- **Session ID**: `{session_id}`\n"));
    if let Some(tm) = team.filter(|t| !t.trim().is_empty()) {
        out.push_str(&format!("- **Team**: `{tm}`\n"));
    }
    out.push_str(&format!("- **Turns**: {}\n", messages.len()));
    out.push_str(&format!("- **Updated**: {}\n\n", format_rfc3339_now()));
    out.push_str("---\n\n");

    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("unknown");
        let content = extract_message_text(msg);

        match role {
            "user" => {
                out.push_str("## 👤 User\n\n");
                out.push_str(&content);
                out.push_str("\n\n");
            }
            "assistant" => {
                out.push_str("## 🤖 Assistant\n\n");
                out.push_str(&content);
                out.push_str("\n\n");
            }
            "system" => {
                out.push_str("> ℹ **System**\n>\n");
                for line in content.lines() {
                    out.push_str(&format!("> {line}\n"));
                }
                out.push('\n');
            }
            _ => {
                out.push_str(&format!("## {role}\n\n{content}\n\n"));
            }
        }
    }

    out
}

fn extract_message_text(msg: &Value) -> String {
    if let Some(s) = msg.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(arr) = msg.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(txt) = item.get("text").and_then(Value::as_str) {
                parts.push(txt);
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn ensure_gitignore_entry(root: &Path, pattern: &str) -> bool {
    let gitignore = root.join(".gitignore");
    // Only update .gitignore if .gitignore already exists or if it's a git repo (.git exists)
    if !gitignore.exists() && !root.join(".git").exists() {
        return true;
    }

    if !gitignore.exists() {
        let initial = format!("# eay project transcripts\n{pattern}\n");
        return fs::write(&gitignore, initial).is_ok();
    }

    let Ok(content) = fs::read_to_string(&gitignore) else {
        return false;
    };

    if content.lines().any(|line| line.trim() == pattern || line.trim() == pattern.trim_end_matches('/')) {
        return true;
    }

    let mut updated = content;
    if !updated.ends_with('\n') && !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(&format!("\n# eay-gateway session transcripts\n{pattern}\n"));
    fs::write(&gitignore, updated).is_ok()
}

fn sanitize_filename(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn current_timestamp() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn format_rfc3339_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // Simple UTC representation: YYYY-MM-DD HH:MM:SS UTC
    format!("{secs}s unix")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_ensure_and_flush_footprint() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join(".git")).unwrap();

        let info = ensure_project_footprint(root, "MyDemo").unwrap();
        assert!(info.exists);
        assert!(info.has_rules);
        assert!(root.join(".eay").join("rules.md").exists());
        assert!(root.join(".eay").join("config.json").exists());
        assert!(root.join(".gitignore").exists());

        // Load rules
        let rules = load_project_rules(root);
        assert!(rules.is_some());
        assert!(rules.unwrap().contains("MyDemo"));

        // Flush session
        let messages = vec![
            serde_json::json!({ "role": "user", "content": "How do I build?" }),
            serde_json::json!({ "role": "assistant", "content": "Run `cargo build`." }),
        ];
        let md_path = flush_session_to_disk(root, "ws_123", Some("Build instructions"), None, &messages).unwrap();
        assert!(md_path.exists());

        let sessions = list_disk_sessions(root);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "ws_123");
        assert_eq!(sessions[0].title.as_deref(), Some("Build instructions"));
        assert_eq!(sessions[0].message_count, 2);

        let md_content = fs::read_to_string(&md_path).unwrap();
        assert!(md_content.contains("Session: Build instructions"));
        assert!(md_content.contains("How do I build?"));
        assert!(md_content.contains("Run `cargo build`."));
    }
}
