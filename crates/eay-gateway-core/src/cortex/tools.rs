//! The built-in `eay_cortex` agent tool. One read-only tool keeps the per-request schema small:
//! an exact file path, symbol or `knowledge/<id>` returns its detail, anything else is a search.
//! Durable facts go through `save_memory`, which files a Knowledge proposal for human review.

use crate::mcp::McpToolIndex;
use serde_json::{json, Value};
use std::path::Path;

pub const CORTEX_SERVER: &str = "eay_cortex";
pub const CORTEX_TOOL: &str = "cortex";

pub fn tools() -> (Vec<Value>, McpToolIndex) {
    let mut index = McpToolIndex::default();
    let tool = json!({
        "type": "function",
        "function": {
            "name": index.insert_with(CORTEX_SERVER, CORTEX_TOOL, true),
            "description": "Look up Project Cortex before reading files. A file path, symbol or knowledge/<id> returns its detail; other text searches symbols, files, summaries and knowledge.",
            "parameters": {
                "type": "object",
                "properties": { "q": { "type": "string" } },
                "required": ["q"],
            },
        }
    });
    (vec![tool], index)
}

/// Runs the Cortex tool. Errors come back as text for the model.
pub fn call(root: &Path, tool: &str, args: &Value) -> String {
    if tool != CORTEX_TOOL {
        return format!("Unknown tool {tool}");
    }
    let q = args["q"].as_str().unwrap_or("").trim();
    if q.is_empty() {
        return "q is required".into();
    }
    if let Some(detail) = super::get(root, q) {
        return serde_json::to_string_pretty(&detail).unwrap_or_default();
    }
    let hits = super::search(root, q, 15);
    if hits.is_empty() {
        return format!("No Cortex hits for '{q}'. Fall back to find_files / grep.");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_tool_gets_exact_targets_and_searches_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lib.rs"), "pub fn parse_config() {}\n").unwrap();
        crate::cortex::refresh_map(dir.path()).unwrap();

        let (defs, index) = tools();
        assert_eq!(defs.len(), 1);
        let name = defs[0]["function"]["name"].as_str().unwrap();
        assert_eq!(index.resolve(name), Some((CORTEX_SERVER, CORTEX_TOOL)));
        assert!(index.get(name).unwrap().read_only);
        // The schema is the per-request cost; keep it small.
        assert!(defs[0].to_string().len() < 400, "{}", defs[0]);

        assert!(call(dir.path(), CORTEX_TOOL, &json!({ "q": "lib.rs" })).contains("\"kind\": \"file\""));
        assert!(call(dir.path(), CORTEX_TOOL, &json!({ "q": "parse_config" })).contains("\"kind\": \"symbol\""));
        let search = call(dir.path(), CORTEX_TOOL, &json!({ "q": "parse" }));
        assert!(search.starts_with("[symbol] lib.rs:1 parse_config"), "{search}");
        assert!(call(dir.path(), CORTEX_TOOL, &json!({ "q": "zzz" })).contains("Fall back"));
        assert_eq!(call(dir.path(), CORTEX_TOOL, &json!({})), "q is required");
    }
}
