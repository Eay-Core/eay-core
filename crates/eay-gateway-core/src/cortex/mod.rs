//! Project Cortex: a compact, always-current model of a project that agents read instead of
//! re-exploring the repository each session. See `docs/specs/project-cortex.md`.
//!
//! Source of truth lives in `<project_root>/.eay/cortex/` (map, summaries, knowledge, proposals);
//! nothing here needs SQLite, so the folder can be committed and reviewed in PRs.

mod core;
mod graph;
mod knowledge;
mod map;
mod summaries;
mod tools;

pub use self::core::{
    estimate_tokens, get, knowledge_changes, load_settings, render_core, search, top_hotspots, update_settings, CortexSettings, SearchHit,
    DEFAULT_CORE_BUDGET_TOKENS, SETTINGS_FILE,
};
pub use eay_codemap::{extract_symbols, language_for, Lang, Symbol};
pub use graph::{build_graph, imported_by, CortexGraph, GraphEdge, GraphNode, MAX_FILE_GRAPH_NODES};
pub use knowledge::{
    approve_all_proposals, approve_proposal, build_bootstrap_digest, delete_knowledge, file_bootstrap_proposals, get_knowledge,
    list_knowledge, list_proposals, migrate_legacy_memory, propose, reject_all_proposals, reject_proposal, save_knowledge,
    verify_knowledge, KnowledgeEntry, KnowledgeInput, Proposal, KNOWLEDGE_SUBDIR, PROPOSALS_SUBDIR,
};
pub use map::{load_map, rebuild_map, refresh_map, CortexMap, FileEntry, RefreshStats, MAP_FILE};
pub use summaries::{
    add_usage, estimate as estimate_summaries, pending_files, read_summary, request_cost, summary_prompt, used_today, write_summary,
    Summary, SummaryEstimate, SUMMARIES_SUBDIR,
};
pub use tools::{call as call_tool, tools, CORTEX_SERVER, CORTEX_TOOL};

use std::path::{Path, PathBuf};

pub const CORTEX_SUBDIR: &str = "cortex";

pub fn cortex_dir(root: &Path) -> PathBuf {
    root.join(crate::workspace::EAY_DIR).join(CORTEX_SUBDIR)
}

/// Writes via a temp file + rename so a crash or concurrent reader never sees a half-written file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("Invalid path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.tmp-{}", path.file_name().and_then(|n| n.to_str()).unwrap_or("file"), uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("Failed to write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Failed to write {}: {e}", path.display())
    })
}
