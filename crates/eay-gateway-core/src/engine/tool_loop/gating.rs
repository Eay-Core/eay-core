use super::*;

/// Extracts lowercased text from the latest user message for lightweight tool-gating heuristics.
pub(in crate::engine) fn latest_user_text(body: &Value) -> String {
    body.get("messages")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
        .rev()
        .find(|m| m["role"].as_str() == Some("user"))
        .map(|m| match &m["content"] {
            Value::String(s) => s.to_lowercase(),
            Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(" ").to_lowercase(),
            _ => String::new(),
        })
        .unwrap_or_default()
}

/// True if any prior assistant turn in this conversation already called a tool from `server_prefix`.
pub(super) fn messages_used_tool_prefix(body: &Value, server_prefix: &str) -> bool {
    body.get("messages").and_then(|m| m.as_array()).into_iter().flatten().any(|m| {
        m.get("tool_calls")
            .and_then(|tc| tc.as_array())
            .into_iter()
            .flatten()
            .any(|call| call["function"]["name"].as_str().is_some_and(|n| n.starts_with(server_prefix)))
    })
}

pub(super) fn wants_github_tools(user_text: &str, body: &Value) -> bool {
    if messages_used_tool_prefix(body, "mcp__eay_github__") {
        return true;
    }
    const KEYWORDS: &[&str] = &[
        "github",
        "pull request",
        "pr #",
        " pr ",
        "prs",
        "issue",
        "issues",
        "workflow",
        "actions",
        "ci run",
        "repo",
        "repos",
        "merge",
        "gh ",
    ];
    KEYWORDS.iter().any(|kw| user_text.contains(kw))
}

/// Not "group" or "channel" alone: those are everyday words in code.
pub(super) fn wants_telegram_tools(user_text: &str, body: &Value) -> bool {
    const KEYWORDS: &[&str] = &["telegram", "grup", "group chat", "chat folder", "folder chat"];
    messages_used_tool_prefix(body, "mcp__eay_telegram__") || KEYWORDS.iter().any(|kw| user_text.contains(kw))
}

pub(super) fn wants_task_tools(user_text: &str, body: &Value, source: Option<&str>) -> bool {
    if source.is_some_and(|s| s.contains("task")) || messages_used_tool_prefix(body, "mcp__eay_tasks__") {
        return true;
    }
    const KEYWORDS: &[&str] = &[
        "task",
        "tasks",
        "ticket",
        "tickets",
        "to-tickets",
        "kanban",
        "board",
        "blocker",
        "backlog",
        "sprint",
        "milestone",
        "epic",
        "roadmap",
        "issue",
        "issues",
    ];
    KEYWORDS.iter().any(|kw| user_text.contains(kw))
}

pub(in crate::engine) fn wants_media_tools(user_text: &str, body: &Value) -> bool {
    if messages_used_tool_prefix(body, "mcp__eay_media__") {
        return true;
    }
    const KEYWORDS: &[&str] = &[
        "generate image",
        "create image",
        "draw ",
        "illustration",
        "ilustrasi",
        "buatkan gambar",
        "bikin gambar",
        "generate gambar",
        "gambar ",
        "poster",
        "banner",
        "logo",
        "thumbnail",
        "artwork",
        "pdf",
        "docx",
        "word doc",
        "dokumen",
        "document",
        "export csv",
        "buat csv",
        "bikin csv",
        "csv file",
        "laporan",
        "invoice",
        "proposal",
        "report",
        "audio",
        "voiceover",
        "voice over",
        "text to speech",
        "tts",
        "mp3",
        "suara",
        "bacakan",
    ];
    KEYWORDS.iter().any(|kw| user_text.contains(kw))
}

/// "skil" also catches the common misspelling "skils".
pub(super) fn wants_skill_tools(user_text: &str, body: &Value) -> bool {
    user_text.contains("skil") || messages_used_tool_prefix(body, "mcp__eay_skills__")
}

/// Adds the tools every policy permits to `merged`, and remembers how to route calls to them.
pub(super) fn offer_permitted(
    (tools, index): (Vec<Value>, crate::mcp::McpToolIndex),
    policies: &[&crate::mcp::ToolPolicy],
    merged: &mut Vec<Value>,
    mcp_index: &mut crate::mcp::McpToolIndex,
) {
    for t in tools {
        let shown = t["function"]["name"].as_str().unwrap_or("");
        if index.get(shown).is_some_and(|r| crate::mcp::all_permit(policies, r)) {
            merged.push(t);
        }
    }
    mcp_index.extend(index);
}
