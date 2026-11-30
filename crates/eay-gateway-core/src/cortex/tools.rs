//! Built-in `eay_cortex` agent tools: `cortex_search` and `cortex_get` (read-only), and
//! `cortex_propose` (files a Knowledge proposal for human review; never writes Knowledge directly).

use crate::mcp::McpToolIndex;
use serde_json::{json, Value};
use std::path::Path;

pub const CORTEX_SERVER: &str = "eay_cortex";

pub fn tools() -> (Vec<Value>, McpToolIndex) {
    let mut index = McpToolIndex::default();
    let defs = [
        (
            "cortex_search",
            true,
            "Search Project Cortex (symbols, files, file summaries, approved knowledge) before reading files. Returns ranked hits with path, line and a short excerpt. Hits marked stale changed since they were indexed.",
            json!({
                "query": { "type": "string", "description": "Symbol name, file path fragment, or keywords" },
                "limit": { "type": "integer", "description": "Max hits (default 15, max 50)" }
            }),
            vec!["query"],
        ),
        (
            "cortex_get",
            true,
            "Get full Cortex detail for a file path (symbols + summary), a symbol name (all definitions), or a knowledge entry ('knowledge/<id>').",
            json!({ "target": { "type": "string", "description": "File path, symbol name, or knowledge/<id>" } }),
            vec!["target"],
        ),
        (
            "cortex_propose",
            false,
            "Propose a durable project fact (convention, decision, pitfall, lesson) for Project Cortex. A human reviews it before future sessions see it. Use sparingly, for things not obvious from the code.",
            json!({
                "kind": { "type": "string", "enum": ["convention", "decision", "pitfall", "lesson", "fact"] },
                "title": { "type": "string", "description": "Short title (2-8 words)" },
                "body": { "type": "string", "description": "The fact in 1-3 sentences" },
                "sources": { "type": "array", "items": { "type": "string" }, "description": "Project files this is about (relative paths)" }
            }),
            vec!["title", "body"],
        ),
    ];
    let tools = defs
        .into_iter()
        .map(|(name, read_only, desc, props, required)| {
            json!({
                "type": "function",
                "function": {
                    "name": index.insert_with(CORTEX_SERVER, name, read_only),
                    "description": desc,
                    "parameters": { "type": "object", "properties": props, "required": required },
                }
            })
        })
        .collect();
    (tools, index)
}

/// Runs one Cortex tool. Errors come back as text for the model.
pub fn call(root: &Path, tool: &str, args: &Value, session: Option<&str>) -> String {
    match tool {
        "cortex_search" => {
            let query = args["query"].as_str().unwrap_or("").trim();
            if query.is_empty() {
                return "query is required".into();
            }
            let limit = args["limit"].as_u64().unwrap_or(15).clamp(1, 50) as usize;
            let hits = super::search(root, query, limit);
            if hits.is_empty() {
                return format!("No Cortex hits for '{query}'. Fall back to find_files / grep.");
            }
            hits.iter()
                .map(|h| {
                    let loc = h.line.map(|l| format!(":{l}")).unwrap_or_default();
                    let sym = h.symbol.as_deref().map(|s| format!(" {s}")).unwrap_or_default();
                    format!("[{}] {}{loc}{sym} — {}{}", h.kind, h.path, h.excerpt, if h.stale { " (stale)" } else { "" })
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        "cortex_get" => {
            let target = args["target"].as_str().unwrap_or("").trim();
            match super::get(root, target) {
                Some(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                None => format!("Nothing in Cortex for '{target}'. Read the file directly if it exists."),
            }
        }
        "cortex_propose" => {
            let input = super::KnowledgeInput {
                kind: args["kind"].as_str().map(str::to_string),
                title: args["title"].as_str().unwrap_or("").to_string(),
                body: args["body"].as_str().unwrap_or("").to_string(),
                sources: args["sources"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default(),
                pinned: false,
            };
            match super::propose(root, &input, session) {
                Ok(p) => format!("Proposed '{}' ({}). It will reach future sessions once a human approves it.", p.title, p.id),
                Err(e) => format!("Error: {e}"),
            }
        }
        other => format!("Unknown tool {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_search_get_and_propose() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lib.rs"), "pub fn parse_config() {}\n").unwrap();
        crate::cortex::refresh_map(dir.path()).unwrap();

        let (defs, index) = tools();
        assert_eq!(defs.len(), 3);
        let search_name = defs[0]["function"]["name"].as_str().unwrap();
        assert_eq!(index.resolve(search_name), Some((CORTEX_SERVER, "cortex_search")));
        assert!(index.get(search_name).unwrap().read_only);

        let out = call(dir.path(), "cortex_search", &json!({ "query": "parse_config" }), None);
        assert!(out.starts_with("[symbol] lib.rs:1 parse_config"), "{out}");
        assert!(call(dir.path(), "cortex_get", &json!({ "target": "lib.rs" }), None).contains("parse_config"));
        assert!(call(dir.path(), "cortex_search", &json!({ "query": "zzz" }), None).contains("Fall back"));

        let out = call(
            dir.path(),
            "cortex_propose",
            &json!({ "kind": "pitfall", "title": "Config path", "body": "Relative to cwd." }),
            Some("s1"),
        );
        assert!(out.contains("once a human approves"), "{out}");
        assert_eq!(crate::cortex::list_proposals(dir.path()).len(), 1);
        assert!(crate::cortex::list_knowledge(dir.path()).is_empty());
    }
}
