//! The Core (what is prepended to every prompt) and on-demand retrieval (the `cortex` tool). The Core is rendered deterministically from saved files so that, when nothing
//! changed, it is byte-identical across turns and provider prompt caching keeps applying.

use super::{cortex_dir, list_knowledge, load_map, read_summary, write_atomic, CortexMap, KnowledgeEntry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

pub const SETTINGS_FILE: &str = "settings.json";
pub const DEFAULT_CORE_BUDGET_TOKENS: usize = 1_200;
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
/// directory overview with the most significant symbols, cut to fit. It has no counts: they change with
/// almost every edit, which costs the provider's prompt cache, and tell the agent little.
pub fn render_core(root: &Path, budget_tokens: usize) -> String {
    let map = load_map(root).unwrap_or_default();
    let knowledge = list_knowledge(root);
    let budget_chars = budget_tokens * 4;
    let mut out = String::from(
        "Partial project index: most files and symbols are not in it. Look up any location it does not name \
         with the cortex tool before you answer; never guess a path. \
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
        let hotspots = top_hotspots(&map, 5);
        if !hotspots.is_empty() {
            let line = format!("\n## Key Modules\n- {}\n", hotspots.into_iter().map(|(p, _)| p).collect::<Vec<_>>().join(", "));
            if out.len() + line.len() <= budget_chars * 8 / 10 {
                out.push_str(&line);
            }
        }
        out.push_str("\n## Map (… = more, not shown)\n");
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
    let first: String = k.body.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ").chars().take(140).collect();
    format!("- [{}]{}{} {}: {}\n", k.kind, if k.pinned { " (pinned)" } else { "" }, if k.stale { " (stale)" } else { "" }, k.title, first)
}

/// Left out of the overview: symbols of documents, styles and config files, and `mod` lines, which only
/// repeat file names.
const NON_CODE_KINDS: &[&str] = &["impl", "mod", "heading", "key", "section", "element", "rule", "keyframes"];

/// One line per directory with its top symbols, each under its file: with only the folder, models made up
/// the file name instead of looking it up. `…` marks symbols left out. Directories that most files outside them import come
/// first, then other code, then the rest; symbols of the most imported files come first.
fn map_overview(map: &CortexMap) -> Vec<String> {
    let dir_of = |path: &str| path.rsplit_once('/').map_or(".", |(d, _)| d).to_string();
    let importers = importers(map);
    let mut dirs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for path in map.files.keys() {
        dirs.entry(dir_of(path)).or_default().push(path);
    }
    let mut rows: Vec<(usize, usize, String)> = dirs
        .into_iter()
        .map(|(dir, mut files)| {
            let imported_by = |f: &str| importers.get(f).map_or(&[][..], Vec::as_slice);
            let outside: BTreeSet<&str> = files.iter().flat_map(|f| imported_by(f)).copied().filter(|i| dir_of(i) != dir).collect();
            files.sort_by_key(|f| std::cmp::Reverse(imported_by(f).len()));
            let (mut code, mut shown) = (0, 0);
            let mut parts: Vec<String> = Vec::new();
            for f in &files {
                let mut names: Vec<&str> = Vec::new();
                for s in &map.files[*f].symbols {
                    if s.parent.is_some() || NON_CODE_KINDS.contains(&s.kind.as_str()) {
                        continue;
                    }
                    code += 1;
                    if shown < 6 && names.len() < 3 && !names.contains(&s.name.as_str()) {
                        names.push(&s.name);
                        shown += 1;
                    }
                }
                if !names.is_empty() {
                    parts.push(format!("{} ({})", f.rsplit('/').next().unwrap_or(f), names.join(", ")));
                }
            }
            if code > shown {
                parts.push("…".into());
            }
            let line = if parts.is_empty() { format!("- {dir}/") } else { format!("- {dir}/: {}", parts.join(", ")) };
            (outside.len(), code, line)
        })
        .collect();
    rows.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)).then_with(|| a.2.cmp(&b.2)));
    rows.into_iter().map(|(_, _, line)| line).collect()
}

/// Indexed files that import each file, in path order.
fn importers(map: &CortexMap) -> BTreeMap<&str, Vec<&str>> {
    let mut out: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, f) in &map.files {
        for imp in f.imports.iter().filter(|imp| map.files.contains_key(*imp)) {
            out.entry(imp).or_default().push(path);
        }
    }
    out
}

// ---- Retrieval ---------------------------------------------------------------------------------

/// What changed in Knowledge since a session's Core was rendered from `before`, for the newest message:
/// the session keeps its first Core, so this is how new, edited and `(stale)` entries reach the model.
pub fn knowledge_changes(before: &[KnowledgeEntry], now: &[KnowledgeEntry]) -> Option<String> {
    const MAX_LINES: usize = 20;
    let known: HashSet<String> = before.iter().map(knowledge_line).collect();
    let removed = before.iter().filter(|b| !now.iter().any(|n| n.id == b.id)).map(|b| format!("- removed: {}\n", b.title));
    let lines: String = now.iter().map(knowledge_line).filter(|l| !known.contains(l)).chain(removed).take(MAX_LINES).collect();
    (!lines.is_empty()).then(|| format!("[Project Cortex: Knowledge changed since this session started]\n{lines}"))
}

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

/// Top files ranked by how many other indexed files import them (`in_degree >= 2`). Importing a Go
/// package or a C# namespace imports every file in its folder, so files of one folder with the same
/// importers count once, as the file with the most symbols.
pub fn top_hotspots(map: &CortexMap, limit: usize) -> Vec<(String, usize)> {
    let mut groups: BTreeMap<(&str, Vec<&str>), &str> = BTreeMap::new();
    for (path, from) in importers(map).into_iter().filter(|(_, from)| from.len() >= 2) {
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        let shown = groups.entry((dir, from)).or_insert(path);
        if map.files[path].symbols.len() > map.files[*shown].symbols.len() {
            *shown = path;
        }
    }
    let mut rows: Vec<(String, usize)> = groups.into_iter().map(|((_, from), p)| (p.to_string(), from.len())).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(limit);
    rows
}

/// Splits identifiers, camelCase, snake_case, and paths into lowercase search tokens.
fn tokenize_ident(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            cur.push(ch.to_ascii_lowercase());
            prev_lower = ch.is_ascii_lowercase();
        } else {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn match_ratio(hay_lower: &str, hay_tokens: &[String], query_tokens: &[String]) -> (usize, bool) {
    let matched =
        query_tokens.iter().filter(|qt| hay_lower.contains(qt.as_str()) || hay_tokens.iter().any(|ht| ht.contains(qt.as_str()))).count();
    let has_meaningful = query_tokens
        .iter()
        .any(|qt| qt.len() >= 3 && (hay_lower.contains(qt.as_str()) || hay_tokens.iter().any(|ht| ht.contains(qt.as_str()))));
    (matched, has_meaningful)
}

/// Lexical + identifier-aware search over symbols, file paths, knowledge and summaries.
/// Supports camelCase <-> snake_case matching, fan-in boosting, and multi-term partial fallback.
pub fn search(root: &Path, query: &str, limit: usize) -> Vec<SearchHit> {
    let raw_trimmed = query.trim();
    let terms = tokenize_ident(raw_trimmed);
    if terms.is_empty() {
        return Vec::new();
    }
    let min_partial = if terms.len() >= 2 { terms.len().div_ceil(2) } else { 1 };
    let joined_query: String = terms.join("");

    let mut hits = Vec::new();
    let map = load_map(root).unwrap_or_default();

    let mut fan_in: BTreeMap<&str, u32> = BTreeMap::new();
    for f in map.files.values() {
        for imp in &f.imports {
            if map.files.contains_key(imp) {
                *fan_in.entry(imp.as_str()).or_insert(0) += 1;
            }
        }
    }

    for (path, f) in &map.files {
        let bonus = fan_in.get(path.as_str()).copied().unwrap_or(0).min(8);
        let path_lower = path.to_lowercase();
        let path_tokens = tokenize_ident(path);

        for s in &f.symbols {
            let sym_tokens = tokenize_ident(&s.name);
            let sym_joined = sym_tokens.join("");
            let full = match &s.parent {
                Some(p) => format!("{p}::{} {path}", s.name),
                None => format!("{} {path}", s.name),
            };
            let full_lower = full.to_lowercase();
            let mut combined_tokens = sym_tokens;
            if let Some(p) = &s.parent {
                combined_tokens.extend(tokenize_ident(p));
            }
            combined_tokens.extend(path_tokens.iter().cloned());

            let (matched, meaningful) = match_ratio(&full_lower, &combined_tokens, &terms);
            if matched == terms.len() || (terms.len() >= 2 && matched >= min_partial && meaningful) {
                let exact = s.name.eq_ignore_ascii_case(raw_trimmed) || (!joined_query.is_empty() && sym_joined == joined_query);
                let prefix = !exact && (!joined_query.is_empty() && sym_joined.starts_with(&joined_query));
                let base_score = if exact {
                    110
                } else if matched == terms.len() && prefix {
                    90
                } else if matched == terms.len() {
                    65
                } else {
                    25 + ((matched * 12) / terms.len()) as u32
                };
                let qualified = s.parent.as_ref().map_or_else(|| s.name.clone(), |p| format!("{p}::{}", s.name));
                hits.push(SearchHit {
                    kind: "symbol",
                    path: path.clone(),
                    symbol: Some(qualified.clone()),
                    line: Some(s.line),
                    excerpt: format!("{} {qualified}", s.kind),
                    stale: false,
                    score: base_score + bonus,
                });
            }
        }

        let (path_matched, path_meaningful) = match_ratio(&path_lower, &path_tokens, &terms);
        if path_matched == terms.len() || (terms.len() >= 2 && path_matched >= min_partial && path_meaningful) {
            let base = if path_matched == terms.len() { 45 } else { 22 };
            hits.push(SearchHit {
                kind: "file",
                path: path.clone(),
                symbol: None,
                line: None,
                excerpt: format!("{} bytes · {} symbols", f.size, f.symbols.len()),
                stale: false,
                score: base + bonus,
            });
        }

        if let Some(sum) = read_summary(root, path, Some(&f.hash)) {
            let sum_lower = sum.text.to_lowercase();
            let (sum_matched, sum_meaningful) = match_ratio(&sum_lower, &[], &terms);
            if sum_matched == terms.len() || (terms.len() >= 2 && sum_matched >= min_partial && sum_meaningful) {
                let base = if sum_matched == terms.len() { 55 } else { 28 };
                hits.push(SearchHit {
                    kind: "summary",
                    path: path.clone(),
                    symbol: None,
                    line: None,
                    excerpt: excerpt(&sum.text, &terms[0]),
                    stale: sum.stale,
                    score: base + bonus,
                });
            }
        }
    }

    for k in list_knowledge(root) {
        let hay = format!("{} {} {}", k.title, k.body, k.sources.join(" "));
        let hay_lower = hay.to_lowercase();
        let hay_tokens = tokenize_ident(&hay);
        let (matched, meaningful) = match_ratio(&hay_lower, &hay_tokens, &terms);
        if matched == terms.len() || (terms.len() >= 2 && matched >= min_partial && meaningful) {
            let title_hit = k.title.to_lowercase().contains(&terms[0]);
            let score = if matched == terms.len() {
                if title_hit {
                    95
                } else {
                    75
                }
            } else if title_hit {
                42
            } else {
                32
            };
            hits.push(SearchHit {
                kind: "knowledge",
                path: format!("knowledge/{}", k.id),
                symbol: None,
                line: None,
                excerpt: format!("{}: {}", k.title, excerpt(&k.body, &terms[0])),
                stale: k.stale,
                score,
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

fn file_detail_json(root: &Path, map: &CortexMap, path: &str, f: &super::FileEntry) -> Value {
    let summary = read_summary(root, path, Some(&f.hash));
    let importers = super::imported_by(map, path);
    json!({
        "kind": "file",
        "path": path,
        "size": f.size,
        "lang": f.lang,
        "symbols": f.symbols,
        "imports": f.imports,
        "imported_by": importers,
        "summary": summary.as_ref().map(|s| &s.text),
        "stale": summary.as_ref().is_some_and(|s| s.stale),
    })
}

/// Full detail for a knowledge id (`knowledge/<id>`), a file path (exact or unambiguous suffix), or a symbol name.
pub fn get(root: &Path, target: &str) -> Option<Value> {
    let target = target.trim().trim_start_matches("./");
    if target.is_empty() {
        return None;
    }
    if let Some(id) = target.strip_prefix("knowledge/") {
        let k = super::get_knowledge(root, id).ok().flatten()?;
        return Some(json!({ "kind": "knowledge", "entry": k, "stale": k.stale }));
    }
    let map = load_map(root)?;
    if let Some(f) = map.files.get(target) {
        return Some(file_detail_json(root, &map, target, f));
    }

    // Unambiguous suffix or case-insensitive file path resolution (e.g. `token.rs` -> `src/auth/token.rs`)
    if target.contains('.') || target.contains('/') {
        let lower = target.to_lowercase();
        let slash_suffix = format!("/{lower}");
        let suffix_matches: Vec<&String> = map
            .files
            .keys()
            .filter(|p| {
                let pl = p.to_lowercase();
                pl == lower || pl.ends_with(&slash_suffix)
            })
            .collect();
        if suffix_matches.len() == 1 {
            let resolved = suffix_matches[0];
            if let Some(f) = map.files.get(resolved) {
                return Some(file_detail_json(root, &map, resolved, f));
            }
        } else if suffix_matches.len() > 1 {
            let candidates: Vec<&str> = suffix_matches.into_iter().take(12).map(String::as_str).collect();
            return Some(json!({
                "kind": "ambiguous_file",
                "query": target,
                "candidates": candidates,
                "stale": false,
            }));
        }
    }

    let wanted = target.rsplit("::").next().unwrap_or(target);
    let mut matches: Vec<Value> = map
        .files
        .iter()
        .flat_map(|(p, f)| f.symbols.iter().filter(|s| s.name == wanted).map(move |s| json!({ "path": p, "symbol": s })))
        .take(20)
        .collect();
    if matches.is_empty() {
        let wanted_tokens = tokenize_ident(wanted).join("");
        matches = map
            .files
            .iter()
            .flat_map(|(p, f)| {
                let wt = wanted_tokens.clone();
                f.symbols
                    .iter()
                    .filter(move |s| s.name.eq_ignore_ascii_case(wanted) || (!wt.is_empty() && tokenize_ident(&s.name).join("") == wt))
                    .map(move |s| json!({ "path": p, "symbol": s }))
            })
            .take(20)
            .collect();
    }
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
        assert!(core.contains("- src/auth/: token.rs (refresh_token, Session)"), "{core}");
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
    fn overview_lists_imported_code_first_and_skips_headings_and_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        for i in 0..5 {
            write(&format!("icons/i{i}.svg"), "<svg/>");
            write(&format!("pages/p{i}.ts"), "import { b } from '../lib/b';\nexport function page() {}\n");
        }
        write("lib/a.ts", "export function a() {}\nexport function a2() {}\nexport function a3() {}\nexport function a4() {}\n");
        write("lib/b.ts", "export function b() {}\n");
        write("docs/changelog.md", "# Changelog\n\n## Fixed\n\n## Fixed\n");
        refresh_map(dir.path()).unwrap();
        let core = render_core(dir.path(), 3_000);
        let map: Vec<&str> = core.split("## Map").nth(1).unwrap().lines().skip(1).collect();
        assert_eq!(
            map,
            [
                "- lib/: b.ts (b), a.ts (a, a2, a3), …",
                "- pages/: p0.ts (page), p1.ts (page), p2.ts (page), p3.ts (page), p4.ts (page)",
                "- docs/",
                "- icons/"
            ]
        );
    }

    #[test]
    fn core_is_the_same_after_an_edit_that_changes_nothing_it_shows() {
        let dir = project();
        let file = dir.path().join("src/auth/token.rs");
        let edit = |text: &str| {
            fs::write(&file, text).unwrap();
            refresh_map(dir.path()).unwrap();
            render_core(dir.path(), 3_000)
        };
        let before = edit("fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n");
        assert_eq!(before, edit("fn a() { b() }\nfn b() {}\nfn c() {}\nfn d() {}\nfn e() {}\n"));
        assert_ne!(before, edit("fn renamed() {}\nfn b() {}\nfn c() {}\nfn d() {}\n"));
    }

    #[test]
    fn key_modules_show_a_go_package_once() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("go.mod", "module example.com/app\n");
        write("db/a.go", "package db\nfunc A() {}\n");
        write("db/store.go", "package db\nfunc Open() {}\nfunc Close() {}\n");
        write("log/log.go", "package log\nfunc Info() {}\n");
        for i in 0..3 {
            let log = if i < 2 { "import \"example.com/app/log\"\n" } else { "" };
            write(&format!("api/h{i}.go"), &format!("package api\nimport \"example.com/app/db\"\n{log}func H{i}() {{}}\n"));
        }
        let (map, _) = refresh_map(dir.path()).unwrap();
        assert_eq!(top_hotspots(&map, 5), [("db/store.go".to_string(), 3), ("log/log.go".to_string(), 2)]);
    }

    #[test]
    fn knowledge_changes_lists_new_stale_and_removed_entries() {
        let dir = project();
        let before = list_knowledge(dir.path());
        assert_eq!(knowledge_changes(&before, &before), None);
        fs::write(dir.path().join("src/auth/token.rs"), "pub fn refresh_token() { changed() }\n").unwrap();
        refresh_map(dir.path()).unwrap();
        let note = knowledge_changes(&before, &list_knowledge(dir.path())).unwrap();
        assert!(note.contains("- [pitfall] (pinned) (stale) Token refresh: Never refresh"), "{note}");
        assert!(knowledge_changes(&before, &[]).unwrap().contains("- removed: Token refresh"));
        assert!(knowledge_changes(&[], &before).unwrap().contains("Token refresh"));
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
        assert_eq!(get(dir.path(), "token.rs").unwrap()["path"], "src/auth/token.rs", "unambiguous suffix resolves");
        assert_eq!(
            get(dir.path(), "refreshToken").unwrap()["definitions"][0]["path"],
            "src/auth/token.rs",
            "camelCase resolves snake_case"
        );
        assert_eq!(search(dir.path(), "refreshToken", 5)[0].path, "src/auth/token.rs", "camelCase search matches snake_case symbol");
        assert_eq!(get(dir.path(), "knowledge/token-refresh").unwrap()["entry"]["kind"], "pitfall");
        assert!(get(dir.path(), "missing.rs").is_none());
    }
}
