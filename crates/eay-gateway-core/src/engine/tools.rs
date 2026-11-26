//! Gateway-provided tools (delegate, say, ask-user), skill injection and MCP tool discovery.

use super::*;

/// Name of the gateway-provided tool that lets a model start subagents.
pub const DELEGATE_TOOL: &str = "eay_delegate";

/// Team thread for the lead and the workers it started. Other runs cannot see it.
pub const SAY_TOOL: &str = "eay_say";

/// Deepest chain of subagents a model may build with `delegate`.
pub const MAX_DELEGATE_DEPTH: u32 = 3;

/// The `eay_delegate` tool. `agents` are the saved agent profiles the model may hand work to
/// (name, description); they are listed so the model knows which specialists exist.
pub(super) fn delegate_tool_schema(agents: &[(String, String)]) -> Value {
    let mut description = String::from(
        "Hand an independent subtask to a subagent and get its final answer back. Use it for work that can be done separately (research one topic, review one file). Call it several times in one reply to run subtasks at the same time. Give the subagent everything it needs in `task`; it cannot see this conversation, but it shares this run's team thread (eay_say) with you and the other workers.",
    );
    let mut props = json!({
        "role": { "type": "string", "description": "Short role, e.g. 'Test writer'" },
        "task": { "type": "string", "description": "Complete instructions for the subagent" },
        "model": { "type": "string", "description": "Optional model id; defaults to this request's model" }
    });
    if !agents.is_empty() {
        description.push_str(
            "\n\nSaved agents you can hand work to with `agent` (each brings its own model, skills, personality and tool limits):",
        );
        for (name, desc) in agents {
            description.push_str(&format!("\n- {name}{}", if desc.is_empty() { String::new() } else { format!(": {desc}") }));
        }
        let names: Vec<&str> = agents.iter().map(|(n, _)| n.as_str()).collect();
        props["agent"] = json!({ "type": "string", "enum": names, "description": "Optional saved agent to run the subtask as" });
    }
    json!({
        "type": "function",
        "function": {
            "name": DELEGATE_TOOL,
            "description": description,
            "parameters": { "type": "object", "properties": props, "required": ["role", "task"] }
        }
    })
}

pub(super) fn say_tool_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": SAY_TOOL,
            "description": "Read this run's team thread, and optionally post a note the lead and the other workers in this run can see. Agents that are not part of this run cannot see it. Omit message to only read.",
            "parameters": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "Note to post. Leave out to only read the thread." }
                }
            }
        }
    })
}

pub(super) const SKILLS_SERVER: &str = "eay_skills";

pub(super) const ASK_USER_TOOL: &str = "eay_ask_user";

/// Built-in interactive follow-up question tool (renders a structured UI card in eay-workspace and waits for user answers).
pub(super) fn ask_user_tool() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": ASK_USER_TOOL,
            "description": "Ask the user one or more structured follow-up questions in an interactive UI card (multiple-choice options, multi-select, or short text inputs) and wait for their answers. Prefer this tool over plain-text numbered questions whenever clarifying requirements, conducting a discovery/grill interview, or confirming design preferences.",
            "parameters": {
                "type": "object",
                "properties": {
                    "questions": {
                        "type": "array",
                        "description": "1 to 5 concise questions to present in the interactive card.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": { "type": "string", "description": "Clear, concise question text." },
                                "options": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "Optional list of choices (put recommended option first). Omit for free-text input."
                                },
                                "multi_select": {
                                    "type": "boolean",
                                    "description": "Set true if the user can select multiple options."
                                },
                                "placeholder": {
                                    "type": "string",
                                    "description": "Optional hint/placeholder for free-text or custom 'Other' input."
                                }
                            },
                            "required": ["question"]
                        }
                    }
                },
                "required": ["questions"]
            }
        }
    })
}

/// Built-in read-only `eay_skills__read_skill` tool for progressive disclosure of Gateway Skills.
pub(super) fn skill_tools() -> (Vec<Value>, crate::mcp::McpToolIndex) {
    let mut index = crate::mcp::McpToolIndex::default();
    let read_name = index.insert_with(SKILLS_SERVER, "read_skill", true);
    let defs = vec![json!({
        "type": "function",
        "function": {
            "name": read_name,
            "description": "Load the full instructions of an enabled Gateway Skill by name from [Available Gateway Skills]. Call this before applying a specialized skill.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Exact skill name from [Available Gateway Skills]" }
                },
                "required": ["name"]
            }
        }
    })];
    (defs, index)
}

pub(super) fn split_model_and_skills(raw: &str) -> (&str, Vec<String>) {
    let mut parts = raw.split('+');
    let base = parts.next().unwrap_or(raw).trim();
    let skills = parts.map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
    (base, skills)
}

impl GatewayEngine {
    /// Avoids spawning every stdio MCP server on every chat request just to list its tools.
    pub(super) async fn mcp_tools_cached(&self, srv: &crate::store::McpServerRecord) -> (Vec<Value>, crate::mcp::McpToolIndex) {
        const TTL: std::time::Duration = std::time::Duration::from_secs(300);
        let key = format!("{}@{}", srv.name, srv.updated_at);
        if let Some((at, tools, index)) = self.mcp_tools.lock().get(&key) {
            if at.elapsed() < TTL {
                return (tools.clone(), index.clone());
            }
        }
        match crate::mcp::list_tools_indexed(&self.http_client, srv).await {
            Ok((tools, index)) => {
                self.mcp_tools.lock().insert(key, (std::time::Instant::now(), tools.clone(), index.clone()));
                (tools, index)
            }
            Err(e) => {
                tracing::warn!("[mcp] tools/list failed for '{}': {e}", srv.name);
                Default::default()
            }
        }
    }

    pub(super) fn resolve_mcp_servers(&self, requested: &[String]) -> Vec<crate::store::McpServerRecord> {
        if requested.is_empty() {
            return Vec::new();
        }
        let all: Vec<_> = self.store.list_mcp_servers().into_iter().filter(|s| s.enabled).collect();
        if requested.iter().any(|r| r == "*") {
            return all;
        }
        all.into_iter().filter(|s| requested.iter().any(|r| r == &s.name)).collect()
    }

    /// Injects requested skills into the system prompt.
    ///
    /// - Explicitly named skills (e.g. `["rust"]`) are injected in full.
    /// - Wildcard `"*"` (All enabled) uses **progressive disclosure**: only a compact catalog of
    ///   skill names and short descriptions is injected (~150 tokens instead of thousands), and the
    ///   built-in `eay_skills__read_skill` tool is attached so the agent loads full instructions
    ///   on-demand only when relevant.
    ///
    /// Returns `true` when at least one skill was placed in the progressive-disclosure catalog.
    pub(super) fn inject_skills(&self, body: &mut Value, skill_names: &[String]) -> bool {
        let mut seen = std::collections::HashSet::new();
        let mut blocks = Vec::new();
        let include_all = skill_names.iter().any(|raw| raw.trim() == "*");
        // Explicitly named skills are always injected in full.
        for raw in skill_names {
            let name = raw.trim();
            if name.is_empty() || name == "*" || !seen.insert(name.to_string()) {
                continue;
            }
            if let Some(skill) = self.store.get_skill(name).filter(|s| s.enabled) {
                blocks.push(format!("[Gateway Skill: {}]\n{}", skill.name, skill.prompt));
            }
        }
        // Wildcard `"*"` lists remaining enabled skills as a compact index for on-demand loading.
        let mut catalog_lines = Vec::new();
        if include_all {
            for skill in self.store.list_skills() {
                if skill.enabled && seen.insert(skill.name.clone()) {
                    let desc = skill.description.trim();
                    if desc.is_empty() {
                        catalog_lines.push(format!("- {}", skill.name));
                    } else {
                        let short: String = desc.chars().take(180).collect();
                        catalog_lines.push(format!("- {}: {}", skill.name, short));
                    }
                }
            }
        }
        let has_catalog = !catalog_lines.is_empty();
        if has_catalog {
            blocks.push(format!(
                "[Available Gateway Skills]\nThe following Gateway Skills are enabled and ready to load on-demand via `mcp__eay_skills__read_skill`:\n{}\n\nSKILL & FOLLOW-UP DECISION RULES:\n1. Before planning, editing code, or answering, check if any skill above matches the user's request (or if the user mentioned `@skill-name` / `/skill-name`). If one or more skills apply, you MUST call `mcp__eay_skills__read_skill` with the skill `name` first and follow its instructions.\n2. If the user asks what skills are available or enabled, list the skills from `[Available Gateway Skills]` above.\n3. Smart Follow-Up Decision (`eay_ask_user`): If the request is clear and actionable, execute directly without unnecessary questions. If key requirements are ambiguous, or an active skill/workflow (such as `grill-me`, `grilling`, discovery, or spec planning) requires interviewing the user, ALWAYS call the `eay_ask_user` tool (putting your recommended option first) instead of writing plain-text `Q1/Q2` lists.",
                catalog_lines.join("\n")
            ));
        }
        if blocks.is_empty() {
            return false;
        }
        let combined = blocks.join("\n\n");
        if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
            msgs.insert(0, json!({ "role": "system", "content": combined }));
        }
        has_catalog
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_model_and_skills_returns_the_bare_model_when_there_is_no_suffix() {
        assert_eq!(split_model_and_skills("gpt-4o"), ("gpt-4o", Vec::<String>::new()));
    }

    #[test]
    fn split_model_and_skills_reads_each_plus_suffix_as_a_skill() {
        assert_eq!(split_model_and_skills("gpt-4o+review+docs"), ("gpt-4o", vec!["review".to_string(), "docs".to_string()]));
    }

    #[test]
    fn split_model_and_skills_trims_and_drops_empty_suffixes() {
        assert_eq!(split_model_and_skills(" gpt-4o + review ++ "), ("gpt-4o", vec!["review".to_string()]));
    }

    #[test]
    fn the_delegate_tool_is_offered_under_its_public_name() {
        let schema = delegate_tool_schema(&[("coder".into(), "writes code".into())]);
        assert_eq!(schema["function"]["name"], DELEGATE_TOOL);
    }

    #[test]
    fn the_delegate_tool_lists_the_agents_it_may_hand_work_to() {
        let schema = delegate_tool_schema(&[("coder".into(), "writes code".into())]);
        assert!(schema.to_string().contains("coder"));
    }
}
