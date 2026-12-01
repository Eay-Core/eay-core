//! The Core (what is prepended to every prompt) and on-demand retrieval (the `cortex` tool). The Core is rendered deterministically from saved files so that, when nothing
//! changed, it is byte-identical across turns and provider prompt caching keeps applying.

use super::{cortex_dir, list_knowledge, load_map, read_summary, write_atomic, CortexMap, KnowledgeEntry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub const SETTINGS_FILE: &str = "settings.json";
pub const DEFAULT_CORE_BUDGET_TOKENS: usize = 3_000;
/// Below this many indexed files the agent reads files directly for less than the Core and tool
/// schema would cost, so Cortex stays out of the prompt.
pub const DEFAULT_MIN_FILES: usize = 40;
const MIN_BUDGET: usize = 500;
const MAX_BUDGET: usize = 16_000;

/// Rough tokens for prose/code: ~4 characters each. Used for budgets and accounting.
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CortexSettings {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "default_budget")]
    pub core_budget_tokens: usize,
    /// Inject Cortex only when the project has at least this many indexed files (0 = always).
    #[serde(default = "default_min_files")]
    pub min_files: usize,
    #[serde(default)]
    pub summaries_enabled: bool,
    #[serde(default = "default_daily_cap")]
    pub summaries_daily_token_cap: u64,
    /// Model used for summaries; `auto` lets the router pick.
    #[serde(default = "default_summary_model")]
    pub summaries_model: String,
}

fn yes() -> bool {
    true
}
fn default_budget() -> usize {
    DEFAULT_CORE_BUDGET_TOKENS
}
fn default_min_files() -> usize {
    DEFAULT_MIN_FILES
}
fn default_daily_cap() -> u64 {
    200_000
}
fn default_summary_model() -> String {
    "auto".into()
}

impl Default for CortexSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            core_budget_tokens: DEFAULT_CORE_BUDGET_TOKENS,
            min_files: DEFAULT_MIN_FILES,
            summaries_enabled: false,
            summaries_daily_token_cap: default_daily_cap(),
            summaries_model: default_summary_model(),
        }
    }
}

pub fn load_settings(root: &Path) -> CortexSettings {
    std::fs::read_to_string(cortex_dir(root).join(SETTINGS_FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Applies a JSON patch of known fields and saves. Unknown fields are rejected.
pub fn update_settings(root: &Path, patch: &Value) -> Result<CortexSettings, String> {
    let obj = patch.as_object().ok_or("Settings patch must be a JSON object")?;
    let mut s = load_settings(root);
    for (k, v) in obj {
        match k.as_str() {
            "enabled" => s.enabled = v.as_bool().ok_or("enabled must be a boolean")?,
            "core_budget_tokens" => {
                let n = v.as_u64().ok_or("core_budget_tokens must be a number")? as usize;
                s.core_budget_tokens = n.clamp(MIN_BUDGET, MAX_BUDGET);
            }
            "min_files" => s.min_files = v.as_u64().ok_or("min_files must be a number")?.min(1_000_000) as usize,
            "summaries_enabled" => s.summaries_enabled = v.as_bool().ok_or("summaries_enabled must be a boolean")?,
            "summaries_daily_token_cap" => s.summaries_daily_token_cap = v.as_u64().ok_or("summaries_daily_token_cap must be a number")?,
            "summaries_model" => {
                let m =
                    v.as_str().map(str::trim).filter(|m| !m.is_empty() && m.len() <= 200).ok_or("summaries_model must be a model id")?;
                s.summaries_model = m.to_string();
            }
            other => return Err(format!("Unknown setting '{other}'")),
        }
    }
    write_atomic(&cortex_dir(root).join(SETTINGS_FILE), serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?.as_bytes())?;
    Ok(s)
}

/// Renders the Core within `budget_tokens`: knowledge first (pinned, then newest), then a
/// directory overview with the most significant symbols, cut to fit.
pub fn render_core(root: &Path, budget_tokens: usize) -> String {
    let map = load_map(root).unwrap_or_default();
    let knowledge = list_knowledge(root);
    let budget_chars = budget_tokens * 4;
    let mut out = String::from(
        "Project index. Use the cortex tool for exact locations; never guess a path. \
         (stale) = changed since written; verify.\n",
    );

    if !knowledge.is_empty() {
        out.push_str("\n## Knowledge\n");
        for k in &knowledge {
            let line = knowledge_line(k);
            if out.len() + line.len() > budget_chars * 6 / 10 {
                out.push_str(&format!("- … {} more (use cortex)\n", knowledge.len() - out.matches("\n- ").count()));
                break;
            }
            out.push_str(&line);
        }
    }

    if !map.files.is_empty() {
        out.push_str(&format!("\n## Map ({} files, {} symbols)\n", map.files.len(), map.symbol_count()));
        for line in map_overview(&map) {
            if out.len() + line.len() + 1 > budget_chars {
                out.push_str("… (truncated; use cortex)\n");
                break;
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn knowledge_line(k: &KnowledgeEntry) -> String {
    let first: String = k.body.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ").chars().take(220).collect();
    format!("- [{}]{}{} {}: {}\n", k.kind, if k.pinned { " (pinned)" } else { "" }, if k.stale { " (stale)" } else { "" }, k.title, first)
}

/// One line per directory (files, top symbols), largest directories first, stable order.
/// One line per directory (files, top symbols), largest directories first, stable order.
fn map_overview(map: &CortexMap) -> Vec<String> {
    let mut dirs: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    for (path, f) in &map.files {
        let dir = path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_else(|| ".".into());
        let e = dirs.entry(dir).or_default();
        e.0 += 1;
        for s in f.symbols.iter().filter(|s| s.parent.is_none() && s.kind != "impl") {
            if e.1.len() < 8 {
                e.1.push(s.name.clone());
            }
        }
    }
    let mut rows: Vec<(String, usize, Vec<String>)> = dirs.into_iter().map(|(d, (n, s))| (d, n, s)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    rows.into_iter()
        .map(
            |(d, n, syms)| if syms.is_empty() { format!("- {d}/ ({n} files)") } else { format!("- {d}/ ({n} files): {}", syms.join(", ")) },
        )
        .collect()
}

// ---- Retrieval ---------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    /// "symbol", "file", "knowledge" or "summary".
    pub kind: &'static str,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub excerpt: String,
    pub stale: bool,
    #[serde(skip)]
    score: u32,
}

/// Lexical search over symbols, file paths, knowledge and summaries. Every query term must match
/// somewhere; exact symbol names rank highest.
pub fn search(root: &Path, query: &str, limit: usize) -> Vec<SearchHit> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).filter(|t| !t.is_empty()).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let all_in = |hay: &str| {
        let h = hay.to_lowercase();
        terms.iter().all(|t| h.contains(t.as_str()))
    };
    let mut hits = Vec::new();
    let map = load_map(root).unwrap_or_default();

    for (path, f) in &map.files {
        for s in &f.symbols {
            let full = match &s.parent {
                Some(p) => format!("{p}::{} {path}", s.name),
                None => format!("{} {path}", s.name),
            };
            if all_in(&full) {
                let exact = terms.len() == 1 && s.name.eq_ignore_ascii_case(&terms[0]);
                hits.push(SearchHit {
                    kind: "symbol",
                    path: path.clone(),
                    symbol: Some(s.parent.as_ref().map_or_else(|| s.name.clone(), |p| format!("{p}::{}", s.name))),
                    line: Some(s.line),
                    excerpt: format!("{} {}", s.kind, s.name),
                    stale: false,
                    score: if exact { 100 } else { 60 },
                });
            }
        }
        if all_in(path) {
            hits.push(SearchHit {
                kind: "file",
                path: path.clone(),
                symbol: None,
                line: None,
                excerpt: format!("{} bytes", f.size),
                stale: false,
                score: 40,
            });
        }
        if let Some(sum) = read_summary(root, path, Some(&f.hash)) {
            if all_in(&sum.text) {
                hits.push(SearchHit {
                    kind: "summary",
                    path: path.clone(),
                    symbol: None,
                    line: None,
                    excerpt: excerpt(&sum.text, &terms[0]),
                    stale: sum.stale,
                    score: 50,
                });
            }
        }
    }
    for k in list_knowledge(root) {
        let hay = format!("{} {} {}", k.title, k.body, k.sources.join(" "));
        if all_in(&hay) {
            hits.push(SearchHit {
                kind: "knowledge",
                path: format!("knowledge/{}", k.id),
                symbol: None,
                line: None,
                excerpt: format!("{}: {}", k.title, excerpt(&k.body, &terms[0])),
                stale: k.stale,
                score: if k.title.to_lowercase().contains(&terms[0]) { 90 } else { 70 },
            });
        }
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.path.cmp(&b.path)).then(a.line.cmp(&b.line)));
    hits.truncate(limit.clamp(1, 100));
    hits
}

fn excerpt(text: &str, term: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = flat.to_lowercase();
    let start = lower.find(term).map(|i| i.saturating_sub(60)).unwrap_or(0);
    let start = (0..=start).rev().find(|i| flat.is_char_boundary(*i)).unwrap_or(0);
    flat[start..].chars().take(200).collect()
}

/// Full detail for a knowledge id (`knowledge/<id>`), a file path, or a symbol name.
pub fn get(root: &Path, target: &str) -> Option<Value> {
    let target = target.trim().trim_start_matches("./");
    if let Some(id) = target.strip_prefix("knowledge/") {
        let k = super::get_knowledge(root, id).ok().flatten()?;
        return Some(json!({ "kind": "knowledge", "entry": k, "stale": k.stale }));
    }
    let map = load_map(root)?;
    if let Some(f) = map.files.get(target) {
        let summary = read_summary(root, target, Some(&f.hash));
        let importers = super::imported_by(&map, target);
        return Some(json!({
            "kind": "file",
            "path": target,
            "size": f.size,
            "lang": f.lang,
            "symbols": f.symbols,
            "imports": f.imports,
            "imported_by": importers,
            "summary": summary.as_ref().map(|s| &s.text),
            "stale": summary.as_ref().is_some_and(|s| s.stale),
        }));
    }
    let wanted = target.rsplit("::").next().unwrap_or(target);
    let matches: Vec<Value> = map
        .files
        .iter()
        .flat_map(|(p, f)| f.symbols.iter().filter(|s| s.name == wanted).map(move |s| json!({ "path": p, "symbol": s })))
        .take(20)
        .collect();
    (!matches.is_empty()).then(|| json!({ "kind": "symbol", "name": wanted, "definitions": matches, "stale": false }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cortex::{refresh_map, save_knowledge, KnowledgeInput};
    use std::fs;

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/auth")).unwrap();
        fs::write(dir.path().join("src/auth/token.rs"), "pub fn refresh_token() {}\npub struct Session;\n").unwrap();
        fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        refresh_map(dir.path()).unwrap();
        save_knowledge(
            dir.path(),
            None,
            &KnowledgeInput {
                kind: Some("pitfall".into()),
                title: "Token refresh".into(),
                body: "Never refresh tokens inside a DB lock.".into(),
                sources: vec!["src/auth/token.rs".into()],
                pinned: true,
            },
            None,
        )
        .unwrap();
        dir
    }

    #[test]
    fn core_lists_knowledge_and_map_within_budget_and_is_stable() {
        let dir = project();
        let core = render_core(dir.path(), 3_000);
        assert!(core.contains("[pitfall] (pinned) Token refresh: Never refresh tokens"));
        assert!(core.contains("src/auth/ (1 files): refresh_token, Session"), "{core}");
        assert_eq!(core, render_core(dir.path(), 3_000), "byte-identical when nothing changed");
        assert!(estimate_tokens(&render_core(dir.path(), 600)) <= 650);
    }

    #[test]
    fn core_truncates_large_maps() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..400 {
            fs::create_dir_all(dir.path().join(format!("m{i}"))).unwrap();
            fs::write(dir.path().join(format!("m{i}/lib.rs")), format!("pub fn f{i}() {{}}\n")).unwrap();
        }
        refresh_map(dir.path()).unwrap();
        let core = render_core(dir.path(), 500);
        assert!(core.contains("truncated"));
        assert!(estimate_tokens(&core) <= 520);
    }

    #[test]
    fn settings_patch_validates_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_settings(dir.path()).enabled);
        let s = update_settings(dir.path(), &json!({ "enabled": false, "core_budget_tokens": 99_999 })).unwrap();
        assert_eq!((s.enabled, s.core_budget_tokens), (false, MAX_BUDGET));
        assert_eq!(load_settings(dir.path()), s);
        assert_eq!(load_settings(dir.path()).min_files, DEFAULT_MIN_FILES);
        assert_eq!(update_settings(dir.path(), &json!({ "min_files": 0 })).unwrap().min_files, 0);
        assert!(update_settings(dir.path(), &json!({ "min_files": "x" })).is_err());
        assert!(update_settings(dir.path(), &json!({ "nope": 1 })).is_err());
        assert!(update_settings(dir.path(), &json!({ "enabled": "yes" })).is_err());
    }

    #[test]
    fn search_ranks_exact_symbols_and_finds_knowledge() {
        let dir = project();
        let hits = search(dir.path(), "refresh_token", 10);
        assert_eq!((hits[0].kind, hits[0].path.as_str(), hits[0].line), ("symbol", "src/auth/token.rs", Some(1)));
        let k = search(dir.path(), "db lock", 10);
        assert_eq!(k[0].kind, "knowledge");
        assert!(search(dir.path(), "nonexistent thing", 10).is_empty());

        fs::write(dir.path().join("src/auth/token.rs"), "pub fn refresh_token() { changed() }\n").unwrap();
        refresh_map(dir.path()).unwrap();
        assert!(search(dir.path(), "db lock", 10)[0].stale, "knowledge whose source changed is stale");
    }

    #[test]
    fn get_resolves_files_symbols_and_knowledge() {
        let dir = project();
        fs::write(dir.path().join("src/main.rs"), "mod auth;\nuse crate::auth::token::refresh_token;\nfn main() { refresh_token(); }\n")
            .unwrap();
        refresh_map(dir.path()).unwrap();

        let main_detail = get(dir.path(), "src/main.rs").unwrap();
        assert!(main_detail["symbols"].as_array().unwrap().iter().any(|s| s["name"] == "main"));
        assert_eq!(main_detail["imports"], json!(["src/auth/token.rs"]));

        let token_detail = get(dir.path(), "src/auth/token.rs").unwrap();
        assert_eq!(token_detail["imported_by"], json!(["src/main.rs"]));

        assert_eq!(get(dir.path(), "Session").unwrap()["definitions"][0]["path"], "src/auth/token.rs");
        assert_eq!(get(dir.path(), "knowledge/token-refresh").unwrap()["entry"]["kind"], "pitfall");
        assert!(get(dir.path(), "missing.rs").is_none());
    }
}
