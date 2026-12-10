use super::*;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

pub(super) fn load_ts_configs(root: &Path, repo_files: &BTreeSet<String>) -> Vec<TsConfig> {
    let mut configs = Vec::new();
    for path in repo_files {
        let name = path.rsplit('/').next().unwrap_or(path);
        if name != "tsconfig.json" && name != "jsconfig.json" {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(root.join(path)) else { continue };
        let clean = strip_jsonc(&raw);
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&clean) else { continue };
        let Some(opts) = val.get("compilerOptions") else { continue };

        let base_url = opts.get("baseUrl").and_then(|v| v.as_str()).map(|s| s.to_string());
        let mut paths = Vec::new();
        if let Some(obj) = opts.get("paths").and_then(|v| v.as_object()) {
            for (pat, arr) in obj {
                let targets: Vec<String> =
                    arr.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                if !targets.is_empty() {
                    paths.push((pat.clone(), targets));
                }
            }
        }
        if base_url.is_some() || !paths.is_empty() {
            configs.push(TsConfig { dir: parent_dir(path).to_string(), base_url, paths });
        }
    }
    configs
}

pub(super) fn load_js_workspaces(root: &Path, repo_files: &BTreeSet<String>, file_set: &HashSet<String>) -> HashMap<String, WorkspacePkg> {
    let mut out = HashMap::new();
    let Some(root_pkg_text) =
        repo_files.contains("package.json").then(|| std::fs::read_to_string(root.join("package.json")).ok()).flatten()
    else {
        return out;
    };
    let Ok(root_pkg) = serde_json::from_str::<serde_json::Value>(&root_pkg_text) else {
        return out;
    };

    let patterns: Vec<String> = match root_pkg.get("workspaces") {
        Some(serde_json::Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        Some(serde_json::Value::Object(obj)) => obj
            .get("packages")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if patterns.is_empty() {
        return out;
    }

    for path in repo_files {
        if !path.ends_with("/package.json") {
            continue;
        }
        let pkg_dir = parent_dir(path);
        if !patterns.iter().any(|pat| workspace_pattern_matches(pat, pkg_dir)) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(path)) else { continue };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let Some(name) = val.get("name").and_then(|v| v.as_str()) else { continue };

        let entry = find_js_pkg_entry(pkg_dir, &val, file_set);
        out.insert(name.to_string(), WorkspacePkg { dir: pkg_dir.to_string(), entry });
    }

    out
}

pub(super) fn workspace_pattern_matches(pattern: &str, pkg_dir: &str) -> bool {
    let pat = pattern.trim().trim_end_matches('/');
    if pat == pkg_dir {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix("/*") {
        if let Some(rest) = pkg_dir.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')) {
            return !rest.contains('/');
        }
    }
    if let Some(prefix) = pat.strip_suffix("/**") {
        return pkg_dir.starts_with(&format!("{prefix}/"));
    }
    false
}

pub(super) fn find_js_pkg_entry(pkg_dir: &str, pkg_json: &serde_json::Value, file_set: &HashSet<String>) -> Option<String> {
    // Check explicit entry fields first
    for field in ["source", "module", "main"] {
        if let Some(rel) = pkg_json.get(field).and_then(|v| v.as_str()) {
            let cand = join_rel(pkg_dir, rel);
            if file_set.contains(&cand) {
                return Some(cand);
            }
        }
    }
    // Check common source entry points
    for rel in ["src/index.ts", "src/index.tsx", "src/index.js", "src/index.mjs", "index.ts", "index.tsx", "index.js"] {
        let cand = join_rel(pkg_dir, rel);
        if file_set.contains(&cand) {
            return Some(cand);
        }
    }
    None
}

pub(super) fn load_rust_crates(root: &Path, repo_files: &BTreeSet<String>, file_set: &HashSet<String>) -> Vec<RustCrate> {
    let mut crates = Vec::new();
    for path in repo_files {
        let is_cargo = path == "Cargo.toml" || path.ends_with("/Cargo.toml");
        if !is_cargo {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(path)) else { continue };
        let Some(pkg_name) = parse_cargo_package_name(&text) else { continue };
        let dir = parent_dir(path).to_string();
        let src_dir = join_rel(&dir, "src");
        let entry = [join_rel(&src_dir, "lib.rs"), join_rel(&src_dir, "main.rs")].into_iter().find(|p| file_set.contains(p));
        crates.push(RustCrate { name: pkg_name.replace('-', "_"), dir, src_dir, entry });
    }
    crates
}

pub(super) fn parse_cargo_package_name(toml_text: &str) -> Option<String> {
    let mut in_package = false;
    for line in toml_text.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        if t.starts_with('[') {
            in_package = t == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = t.strip_prefix("name") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let val = val.trim().trim_matches('"').trim_matches('\'');
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    None
}

pub(super) fn load_go_modules(root: &Path, repo_files: &BTreeSet<String>) -> Vec<GoModule> {
    let mut mods = Vec::new();
    for path in repo_files {
        if path != "go.mod" && !path.ends_with("/go.mod") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(path)) else { continue };
        for line in text.lines() {
            let t = line.split("//").next().unwrap_or("").trim();
            if let Some(rest) = t.strip_prefix("module ") {
                let module_path = rest.trim().trim_matches('"').to_string();
                if !module_path.is_empty() {
                    mods.push(GoModule { module_path, dir: parent_dir(path).to_string() });
                    break;
                }
            }
        }
    }
    mods
}

pub(super) fn load_php_psr4(root: &Path, repo_files: &BTreeSet<String>) -> Vec<PhpPsr4> {
    let mut mappings = Vec::new();
    for path in repo_files {
        if path != "composer.json" && !path.ends_with("/composer.json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(path)) else { continue };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let base_dir = parent_dir(path);
        for section in ["autoload", "autoload-dev"] {
            let Some(psr4) = val.get(section).and_then(|s| s.get("psr-4")).and_then(|v| v.as_object()) else {
                continue;
            };
            for (prefix, target) in psr4 {
                let dirs: Vec<&str> = match target {
                    serde_json::Value::String(s) => vec![s.as_str()],
                    serde_json::Value::Array(arr) => arr.iter().filter_map(|v| v.as_str()).collect(),
                    _ => Vec::new(),
                };
                for d in dirs {
                    let norm_prefix = if prefix.ends_with('\\') { prefix.clone() } else { format!("{prefix}\\") };
                    mappings.push(PhpPsr4 { prefix: norm_prefix, dir: join_rel(base_dir, d) });
                }
            }
        }
    }
    // Longest namespace prefix first
    mappings.sort_by_key(|b| std::cmp::Reverse(b.prefix.len()));
    mappings
}

pub(super) fn load_dart_pkgs(root: &Path, repo_files: &BTreeSet<String>) -> Vec<DartPkg> {
    let mut pkgs = Vec::new();
    for path in repo_files {
        if path != "pubspec.yaml" && !path.ends_with("/pubspec.yaml") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(path)) else { continue };
        for line in text.lines() {
            if line.starts_with(' ') || line.starts_with('\t') {
                continue;
            }
            let t = line.split('#').next().unwrap_or("").trim();
            if let Some(rest) = t.strip_prefix("name:") {
                let name = rest.trim().trim_matches('"').trim_matches('\'').to_string();
                if !name.is_empty() {
                    pkgs.push(DartPkg { name, dir: parent_dir(path).to_string() });
                    break;
                }
            }
        }
    }
    pkgs
}

// ---------------------------------------------------------------------------
// Path & string helpers
// ---------------------------------------------------------------------------
