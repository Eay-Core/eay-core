//! Layer 1 — the Map: a deterministic, LLM-free index of a project (tree, sizes, content hashes,
//! top-level symbols). Refreshed incrementally: only files whose content hash changed are re-parsed.

use super::symbols::{extract_symbols, language_for, Symbol};
use super::{cortex_dir, write_atomic};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

pub const MAP_FILE: &str = "map.json";
/// Files larger than this are listed (size + hash) but not parsed for symbols.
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
    pub removed: usize,
    pub unchanged: usize,
    pub truncated: bool,
}

impl CortexMap {
    pub fn symbol_count(&self) -> usize {
        self.files.values().map(|f| f.symbols.len()).sum()
    }
}

pub fn load_map(root: &Path) -> Option<CortexMap> {
    let text = std::fs::read_to_string(cortex_dir(root).join(MAP_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Walks `root` (respecting `.gitignore` and the usual build folders), re-parses only files whose
/// hash changed since the saved Map, and writes `map.json` back when anything changed.
pub fn refresh_map(root: &Path) -> Result<(CortexMap, RefreshStats), String> {
    let root = root.canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let previous = load_map(&root).unwrap_or_default();
    let mut stats = RefreshStats::default();
    let mut files = BTreeMap::new();

    let walker = ignore::WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !(e.file_type().is_some_and(|t| t.is_dir()) && (crate::workspace::is_skipped_dir(&name) || name == ".eay"))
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
        let lang = language_for(&rel);
        let symbols = match (lang, size <= MAX_PARSE_BYTES, std::str::from_utf8(&bytes)) {
            (Some(l), true, Ok(text)) => {
                stats.parsed += 1;
                extract_symbols(l, text)
            }
            _ => Vec::new(),
        };
        files.insert(rel, FileEntry { size, hash, lang: lang.map(|l| l.name().to_string()), symbols });
    }

    stats.removed = previous.files.keys().filter(|k| !files.contains_key(*k)).count();
    stats.files = files.len();
    let changed = stats.parsed > 0 || stats.removed > 0 || files.len() != previous.files.len() || files != previous.files;
    // Whole seconds: a fractional f64 does not always survive the JSON round trip bit-for-bit.
    let built_at = if changed { crate::store::now().floor() } else { previous.built_at };
    let map = CortexMap { version: 1, built_at, files };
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
        fs::write(r.join("README.md"), "# hi\n").unwrap();
        fs::write(r.join("node_modules/pkg/index.js"), "function nope() {}\n").unwrap();
        fs::write(r.join("generated/out.rs"), "fn ignored() {}\n").unwrap();
        fs::write(r.join(".gitignore"), "generated/\n").unwrap();
        dir
    }

    #[test]
    fn builds_map_with_symbols_and_skips_ignored_paths() {
        let dir = repo();
        let (map, stats) = refresh_map(dir.path()).unwrap();
        assert!(map.files.contains_key("src/lib.rs"));
        assert!(map.files.contains_key("README.md"));
        assert!(!map.files.keys().any(|k| k.starts_with("node_modules/") || k.starts_with("generated/")));
        let names: Vec<_> = map.files["src/lib.rs"].symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Beta"]);
        assert_eq!(map.files["src/app.ts"].symbols[0].name, "gamma");
        assert_eq!(stats.parsed, 2, "README has no grammar, so only .rs and .ts are parsed");
        assert!(dir.path().join(".eay/cortex/map.json").is_file());
    }

    #[test]
    fn refresh_reparses_only_changed_files() {
        let dir = repo();
        refresh_map(dir.path()).unwrap();
        let (_, again) = refresh_map(dir.path()).unwrap();
        assert_eq!(again.parsed, 0, "nothing changed");

        fs::write(dir.path().join("src/lib.rs"), "pub fn alpha() {}\npub fn delta() {}\n").unwrap();
        fs::remove_file(dir.path().join("README.md")).unwrap();
        let (map, stats) = refresh_map(dir.path()).unwrap();
        assert_eq!((stats.parsed, stats.removed), (1, 1));
        assert!(map.files["src/lib.rs"].symbols.iter().any(|s| s.name == "delta"));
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
}
