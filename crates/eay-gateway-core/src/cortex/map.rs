//! Layer 1 — the Map: a deterministic, LLM-free index of a project (tree, sizes, content hashes,
//! top-level symbols, resolved local import edges). Refreshed incrementally: only files whose
//! content hash changed are re-parsed, and import resolution only re-runs for changed files and
//! files whose targets were added or removed.

use super::{cortex_dir, write_atomic};
use eay_codemap::{extract_symbols, language_for, ImportResolver, Lang, Symbol};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const MAP_FILE: &str = "map.json";
pub const MAP_VERSION: u32 = 2;
/// Files larger than this are listed (size + hash) but not parsed for symbols/imports.
const MAX_PARSE_BYTES: u64 = 512 * 1024;
/// Hard cap on indexed files so a huge monorepo cannot stall a turn.
const MAX_FILES: usize = 20_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileEntry {
    pub size: u64,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<Symbol>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CortexMap {
    pub version: u32,
    pub built_at: f64,
    /// Relative path (forward slashes) → entry. BTreeMap keeps `map.json` and the Core stable.
    pub files: BTreeMap<String, FileEntry>,
}

/// What a refresh did, so callers (and tests) can see it stayed incremental.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct RefreshStats {
    pub files: usize,
    pub parsed: usize,
    pub imports_resolved: usize,
    pub removed: usize,
    pub unchanged: usize,
    pub truncated: bool,
}

impl CortexMap {
    pub fn symbol_count(&self) -> usize {
        self.files.values().map(|f| f.symbols.len()).sum()
    }
}

fn load_map_raw(root: &Path) -> Option<CortexMap> {
    let text = std::fs::read_to_string(cortex_dir(root).join(MAP_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Loads the saved Map. Old maps (`version < MAP_VERSION`) are automatically rebuilt on load.
pub fn load_map(root: &Path) -> Option<CortexMap> {
    let map = load_map_raw(root)?;
    if map.version < MAP_VERSION {
        return refresh_map(root).ok().map(|(m, _)| m);
    }
    Some(map)
}

fn is_resolver_config(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    matches!(name, "tsconfig.json" | "jsconfig.json" | "package.json" | "Cargo.toml" | "go.mod" | "composer.json" | "pubspec.yaml")
}

/// Tokens derived from newly added file paths used to quickly detect which unchanged files
/// could possibly reference a newly added target.
fn target_tokens(paths: &HashSet<String>) -> Vec<String> {
    let mut tokens = BTreeSet::new();
    for p in paths {
        let name = p.rsplit('/').next().unwrap_or(p);
        let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
        if !stem.is_empty() && !matches!(stem, "index" | "mod" | "__init__" | "lib" | "main") {
            tokens.insert(stem.to_string());
        }
        if let Some((dir, _)) = p.rsplit_once('/') {
            let parent = dir.rsplit('/').next().unwrap_or(dir);
            if !parent.is_empty() {
                tokens.insert(parent.to_string());
            }
        }
    }
    tokens.into_iter().collect()
}

/// The shared git folder of a linked worktree; `None` for anything else, submodules included.
fn common_git_dir(dir: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(dir.join(".git")).ok()?;
    let git_dir = dir.join(link.trim().strip_prefix("gitdir:")?.trim());
    let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    git_dir.join(common.trim()).canonicalize().ok()
}

/// True for a linked worktree whose files the Map already has: its main checkout is inside `root`, or
/// `root` is a worktree of the same repository. A worktree that is the only checkout (its main
/// repository is bare or elsewhere) stays in the Map.
fn copies_indexed_repo(dir: &Path, root: &Path, own_repo: Option<&Path>) -> bool {
    let Some(common) = common_git_dir(dir) else { return false };
    own_repo == Some(common.as_path())
        || (common.starts_with(root)
            && common.file_name().is_some_and(|n| n == ".git")
            && !std::fs::read_to_string(common.join("config")).is_ok_and(|c| c.contains("bare = true")))
}

/// Walks `root` (respecting `.gitignore` and the usual build folders), re-parses only files whose
/// hash changed since the saved Map, re-resolves imports only for changed files and files whose
/// targets were added or removed, and writes `map.json` back when anything changed.
pub fn refresh_map(root: &Path) -> Result<(CortexMap, RefreshStats), String> {
    let root = root.canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let previous = load_map_raw(&root).filter(|m| m.version >= MAP_VERSION).unwrap_or_default();
    let mut stats = RefreshStats::default();
    let mut files: BTreeMap<String, FileEntry> = BTreeMap::new();
    let mut changed_sources: HashMap<String, (Lang, String)> = HashMap::new();
    let mut changed_paths: HashSet<String> = HashSet::new();

    let project = root.clone();
    let own_repo = common_git_dir(&root);
    let walker = ignore::WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .filter_entry(move |e| {
            if !e.file_type().is_some_and(|t| t.is_dir()) {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !(crate::workspace::is_skipped_dir(&name)
                || name == ".eay"
                || (e.depth() > 0 && copies_indexed_repo(e.path(), &project, own_repo.as_deref())))
        })
        .build();

    for entry in walker.filter_map(Result::ok) {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if files.len() >= MAX_FILES {
            stats.truncated = true;
            break;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(&root) else { continue };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let Ok(bytes) = std::fs::read(path) else { continue };
        let hash = hex::encode(&Sha256::digest(&bytes)[..12]);
        let size = bytes.len() as u64;

        if let Some(old) = previous.files.get(&rel).filter(|old| old.hash == hash) {
            stats.unchanged += 1;
            files.insert(rel, old.clone());
            continue;
        }
        changed_paths.insert(rel.clone());
        let lang = language_for(&rel);
        let symbols = match (lang, size <= MAX_PARSE_BYTES, std::str::from_utf8(&bytes)) {
            (Some(l), true, Ok(text)) => {
                stats.parsed += 1;
                changed_sources.insert(rel.clone(), (l, text.to_string()));
                extract_symbols(l, text)
            }
            _ => Vec::new(),
        };
        files.insert(rel, FileEntry { size, hash, lang: lang.map(|l| l.name().to_string()), symbols, imports: Vec::new() });
    }

    let removed_files: HashSet<String> = previous.files.keys().filter(|k| !files.contains_key(*k)).cloned().collect();
    let added_files: HashSet<String> = files.keys().filter(|k| !previous.files.contains_key(*k)).cloned().collect();
    stats.removed = removed_files.len();

    let config_changed = changed_paths.iter().any(|p| is_resolver_config(p)) || removed_files.iter().any(|p| is_resolver_config(p));

    // Only build the ImportResolver and re-resolve when something actually changed.
    if !changed_sources.is_empty() || !removed_files.is_empty() || !added_files.is_empty() || config_changed {
        let repo_files: BTreeSet<String> = files.keys().cloned().collect();
        let resolver = ImportResolver::new(&root, &repo_files);
        let added_tokens = target_tokens(&added_files);

        // 1. Always resolve imports for newly parsed/changed files.
        for (rel, (lang, text)) in &changed_sources {
            if let Some(entry) = files.get_mut(rel) {
                entry.imports = resolver.resolve_file_imports(*lang, rel, text);
                stats.imports_resolved += 1;
            }
        }

        // 2. Re-resolve unchanged files whose targets were removed, could now match an added
        //    file, or when a project resolver config changed.
        if !removed_files.is_empty() || !added_files.is_empty() || config_changed {
            let unchanged_keys: Vec<String> = files.keys().filter(|k| !changed_sources.contains_key(*k)).cloned().collect();

            for rel in unchanged_keys {
                let Some(lang) = language_for(&rel) else { continue };
                let Some(entry) = files.get(&rel) else { continue };
                if entry.size > MAX_PARSE_BYTES {
                    continue;
                }

                let target_removed = entry.imports.iter().any(|imp| removed_files.contains(imp));
                let needs_check = config_changed || target_removed || !added_tokens.is_empty();
                if !needs_check {
                    continue;
                }

                let Ok(text) = std::fs::read_to_string(root.join(&rel)) else { continue };
                if !config_changed && !target_removed {
                    // Only re-resolve if source text mentions at least one newly added file's stem/parent.
                    if !added_tokens.iter().any(|tok| text.contains(tok.as_str())) {
                        continue;
                    }
                }
                let resolved = resolver.resolve_file_imports(lang, &rel, &text);
                if let Some(entry) = files.get_mut(&rel) {
                    entry.imports = resolved;
                    stats.imports_resolved += 1;
                }
            }
        }
    }

    stats.files = files.len();
    let changed = previous.version < MAP_VERSION
        || stats.parsed > 0
        || stats.removed > 0
        || files.len() != previous.files.len()
        || files != previous.files;
    // Whole seconds: a fractional f64 does not always survive the JSON round trip bit-for-bit.
    let built_at = if changed { crate::store::now().floor() } else { previous.built_at };
    let map = CortexMap { version: MAP_VERSION, built_at, files };
    if changed {
        let json = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
        write_atomic(&cortex_dir(&root).join(MAP_FILE), json.as_bytes())?;
    }
    Ok((map, stats))
}

/// Discards the saved Map and rebuilds it from scratch.
pub fn rebuild_map(root: &Path) -> Result<(CortexMap, RefreshStats), String> {
    let _ = std::fs::remove_file(cortex_dir(root).join(MAP_FILE));
    refresh_map(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::create_dir_all(r.join("src")).unwrap();
        fs::create_dir_all(r.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(r.join("generated")).unwrap();
        fs::write(r.join("src/lib.rs"), "pub fn alpha() {}\npub struct Beta;\n").unwrap();
        fs::write(r.join("src/app.ts"), "export function gamma() {}\n").unwrap();
        fs::write(r.join("NOTES.txt"), "hi\n").unwrap();
        fs::write(r.join("node_modules/pkg/index.js"), "function nope() {}\n").unwrap();
        fs::write(r.join("generated/out.rs"), "fn ignored() {}\n").unwrap();
        fs::write(r.join(".gitignore"), "generated/\n").unwrap();
        dir
    }

    #[test]
    fn builds_map_with_symbols_and_skips_ignored_paths() {
        let dir = repo();
        let (map, stats) = refresh_map(dir.path()).unwrap();
        assert_eq!(map.version, MAP_VERSION);
        assert!(map.files.contains_key("src/lib.rs"));
        assert!(map.files.contains_key("NOTES.txt"));
        assert!(!map.files.keys().any(|k| k.starts_with("node_modules/") || k.starts_with("generated/")));
        let names: Vec<_> = map.files["src/lib.rs"].symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Beta"]);
        assert_eq!(map.files["src/app.ts"].symbols[0].name, "gamma");
        assert_eq!(stats.parsed, 2, "NOTES.txt has no grammar, so only .rs and .ts are parsed");
        assert!(dir.path().join(".eay/cortex/map.json").is_file());
    }

    #[test]
    fn refresh_reparses_only_changed_files() {
        let dir = repo();
        refresh_map(dir.path()).unwrap();
        let (_, again) = refresh_map(dir.path()).unwrap();
        assert_eq!((again.parsed, again.imports_resolved), (0, 0), "nothing changed");

        fs::write(dir.path().join("src/lib.rs"), "pub fn alpha() {}\npub fn delta() {}\n").unwrap();
        fs::remove_file(dir.path().join("NOTES.txt")).unwrap();
        let (map, stats) = refresh_map(dir.path()).unwrap();
        assert_eq!((stats.parsed, stats.removed), (1, 1));
        assert!(map.files["src/lib.rs"].symbols.iter().any(|s| s.name == "delta"));
    }

    /// Writes the files git keeps for a linked worktree at `tree` of the repository at `git_dir`.
    fn link_worktree(git_dir: &Path, tree: &Path) {
        let admin = git_dir.join("worktrees/wt");
        fs::create_dir_all(&admin).unwrap();
        fs::create_dir_all(tree).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(tree.join("copy.rs"), "pub fn copied() {}\n").unwrap();
    }

    fn indexed(root: &Path) -> Vec<String> {
        refresh_map(root).unwrap().0.files.into_keys().filter(|p| p.ends_with(".rs")).collect()
    }

    #[test]
    fn nested_worktrees_of_an_indexed_repo_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::create_dir_all(r.join("app/.git")).unwrap();
        fs::write(r.join("app/main.rs"), "fn main() {}\n").unwrap();
        link_worktree(&r.join("app/.git"), &r.join(".claude/worktrees/wt"));
        // A submodule also has a `.git` file, but it is not a copy.
        fs::create_dir_all(r.join("app/.git/modules/worktrees/lib")).unwrap();
        fs::create_dir_all(r.join("app/worktrees/lib")).unwrap();
        fs::write(r.join("app/worktrees/lib/.git"), "gitdir: ../../.git/modules/worktrees/lib\n").unwrap();
        fs::write(r.join("app/worktrees/lib/lib.rs"), "pub fn lib() {}\n").unwrap();
        assert_eq!(indexed(r), ["app/main.rs", "app/worktrees/lib/lib.rs"]);
        // Opened as its own project, the worktree is indexed.
        assert_eq!(indexed(&r.join(".claude/worktrees/wt")), ["copy.rs"]);
    }

    #[test]
    fn worktrees_without_an_indexed_main_checkout_are_kept() {
        let elsewhere = tempfile::tempdir().unwrap();
        fs::create_dir_all(elsewhere.path().join(".git")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        link_worktree(&elsewhere.path().join(".git"), &dir.path().join("feature"));
        assert_eq!(indexed(dir.path()), ["feature/copy.rs"]);

        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/config"), "[core]\n\tbare = true\n").unwrap();
        link_worktree(&dir.path().join(".git"), &dir.path().join("main"));
        assert_eq!(indexed(dir.path()), ["main/copy.rs"]);
    }

    #[test]
    fn unchanged_refresh_keeps_build_time_and_file_bytes() {
        let dir = repo();
        let (first, _) = refresh_map(dir.path()).unwrap();
        let before = fs::read(dir.path().join(".eay/cortex/map.json")).unwrap();
        let (second, _) = refresh_map(dir.path()).unwrap();
        assert_eq!(first.built_at, second.built_at);
        assert_eq!(before, fs::read(dir.path().join(".eay/cortex/map.json")).unwrap());
    }

    #[test]
    fn v1_map_rebuilds_to_v2_with_imports_on_load() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/util.ts"), "export const x = 1;\n").unwrap();
        fs::write(dir.path().join("src/main.ts"), "import { x } from './util';\nexport const y = x;\n").unwrap();

        // Simulate a legacy v1 map on disk with no imports
        let v1 = serde_json::json!({
            "version": 1,
            "built_at": 100.0,
            "files": {
                "src/util.ts": { "size": 20, "hash": "stale", "lang": "typescript" },
                "src/main.ts": { "size": 50, "hash": "stale", "lang": "typescript" }
            }
        });
        write_atomic(&cortex_dir(dir.path()).join(MAP_FILE), v1.to_string().as_bytes()).unwrap();

        let loaded = load_map(dir.path()).unwrap();
        assert_eq!(loaded.version, 2);
        assert_eq!(loaded.files["src/main.ts"].imports, vec!["src/util.ts"]);
    }

    #[test]
    fn incremental_refresh_reresolves_only_changed_and_affected_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/consumer.ts"), "import { helper } from './helper';\nexport const a = helper;\n").unwrap();
        fs::write(dir.path().join("src/unrelated.ts"), "export const standalone = 42;\n").unwrap();

        // Initially helper.ts does not exist -> consumer has no resolved import
        let (map, _) = refresh_map(dir.path()).unwrap();
        assert!(map.files["src/consumer.ts"].imports.is_empty());

        // Add helper.ts: consumer.ts should re-resolve, unrelated.ts should NOT
        fs::write(dir.path().join("src/helper.ts"), "export const helper = 1;\n").unwrap();
        let (map, stats) = refresh_map(dir.path()).unwrap();
        assert_eq!(stats.parsed, 1, "only newly added helper.ts is symbol-parsed");
        assert_eq!(stats.imports_resolved, 2, "only helper.ts and consumer.ts re-resolve imports");
        assert_eq!(map.files["src/consumer.ts"].imports, vec!["src/helper.ts"]);

        // Remove helper.ts: consumer.ts (which imported it) re-resolves, unrelated.ts does NOT
        fs::remove_file(dir.path().join("src/helper.ts")).unwrap();
        let (map, stats) = refresh_map(dir.path()).unwrap();
        assert_eq!(stats.parsed, 0);
        assert_eq!(stats.removed, 1);
        assert_eq!(stats.imports_resolved, 1, "only consumer.ts had a removed target");
        assert!(map.files["src/consumer.ts"].imports.is_empty());
    }
}
