//! Ecosystem-aware import resolution from raw specifiers to repository-relative file paths.
//!
//! Unresolved or external imports are always skipped — never guessed.

use crate::imports::{extract_raw_imports, ImportKind, RawImport};
use crate::Lang;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

const JS_EXTS: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte", ".json"];
const JS_INDEX_EXTS: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

#[derive(Debug, Clone)]
struct TsConfig {
    /// Directory containing the tsconfig/jsconfig (empty for repo root).
    dir: String,
    base_url: Option<String>,
    /// Alias pattern (e.g. `@/*`) -> replacement templates (e.g. `src/*`).
    paths: Vec<(String, Vec<String>)>,
}

#[derive(Debug, Clone)]
struct WorkspacePkg {
    /// Package directory relative to repo root.
    dir: String,
    /// Resolved entry file relative to repo root (if any).
    entry: Option<String>,
}

#[derive(Debug, Clone)]
struct RustCrate {
    /// Normalized crate name (`-` replaced with `_`).
    name: String,
    /// Directory containing Cargo.toml (empty for repo root).
    dir: String,
    /// Source root directory (usually `<dir>/src` or `src`).
    src_dir: String,
    /// Entry file (`src/lib.rs` or `src/main.rs`).
    entry: Option<String>,
}

#[derive(Debug, Clone)]
struct GoModule {
    module_path: String,
    /// Directory containing go.mod (empty for repo root).
    dir: String,
}

#[derive(Debug, Clone)]
struct PhpPsr4 {
    /// Namespace prefix with trailing backslash, e.g. `App\`.
    prefix: String,
    /// Repo-relative directory with trailing slash or empty.
    dir: String,
}

#[derive(Debug, Clone)]
struct DartPkg {
    name: String,
    /// Directory containing pubspec.yaml (empty for repo root).
    dir: String,
}

/// Resolves raw imports for any file in a repository using project configuration files
/// (`tsconfig.json`, `jsconfig.json`, `package.json`, `Cargo.toml`, `go.mod`, `composer.json`,
/// `pubspec.yaml`) and the set of known repository files.
pub struct ImportResolver {
    files: HashSet<String>,
    /// Directory ("" for root) -> sorted list of files directly inside that directory.
    dir_files: HashMap<String, Vec<String>>,
    /// Suffix path index for Java/Kotlin/Scala/C# lookups: filename stem / suffix -> full paths.
    jvm_files: Vec<String>,
    cs_files: Vec<String>,
    swift_files: Vec<String>,
    ts_configs: Vec<TsConfig>,
    js_workspaces: HashMap<String, WorkspacePkg>,
    rust_crates: Vec<RustCrate>,
    go_modules: Vec<GoModule>,
    php_psr4: Vec<PhpPsr4>,
    dart_pkgs: Vec<DartPkg>,
}

impl ImportResolver {
    /// Builds a resolver by inspecting project configuration files present in `repo_files`.
    pub fn new(root: &Path, repo_files: &BTreeSet<String>) -> Self {
        let mut files = HashSet::with_capacity(repo_files.len());
        let mut dir_files: HashMap<String, Vec<String>> = HashMap::new();
        let mut jvm_files = Vec::new();
        let mut cs_files = Vec::new();
        let mut swift_files = Vec::new();

        for path in repo_files {
            files.insert(path.clone());
            let dir = parent_dir(path).to_string();
            dir_files.entry(dir).or_default().push(path.clone());

            if path.ends_with(".java") || path.ends_with(".kt") || path.ends_with(".kts") || path.ends_with(".scala") {
                jvm_files.push(path.clone());
            } else if path.ends_with(".cs") {
                cs_files.push(path.clone());
            } else if path.ends_with(".swift") {
                swift_files.push(path.clone());
            }
        }

        let ts_configs = load_ts_configs(root, repo_files);
        let js_workspaces = load_js_workspaces(root, repo_files, &files);
        let rust_crates = load_rust_crates(root, repo_files, &files);
        let go_modules = load_go_modules(root, repo_files);
        let php_psr4 = load_php_psr4(root, repo_files);
        let dart_pkgs = load_dart_pkgs(root, repo_files);

        Self { files, dir_files, jvm_files, cs_files, swift_files, ts_configs, js_workspaces, rust_crates, go_modules, php_psr4, dart_pkgs }
    }

    /// Extracts and resolves all local repository imports for a single file.
    /// Returns sorted, deduplicated repo-relative file paths (never includes `file_path` itself).
    pub fn resolve_file_imports(&self, lang: Lang, file_path: &str, source: &str) -> Vec<String> {
        let raw = extract_raw_imports(lang, source);
        self.resolve_raw_imports(file_path, &raw)
    }

    /// Resolves already-extracted raw imports for a file.
    pub fn resolve_raw_imports(&self, file_path: &str, raw: &[RawImport]) -> Vec<String> {
        let mut resolved = BTreeSet::new();
        for imp in raw {
            match imp.kind {
                ImportKind::JsModule => self.resolve_js(file_path, &imp.specifier, &mut resolved),
                ImportKind::RustMod => self.resolve_rust_mod(file_path, &imp.specifier, &mut resolved),
                ImportKind::RustUse => self.resolve_rust_use(file_path, &imp.specifier, &mut resolved),
                ImportKind::Python => self.resolve_python(file_path, &imp.specifier, &mut resolved),
                ImportKind::Go => self.resolve_go(file_path, &imp.specifier, &mut resolved),
                ImportKind::Java => self.resolve_jvm(&imp.specifier, &[".java"], &mut resolved),
                ImportKind::Kotlin => self.resolve_jvm(&imp.specifier, &[".kt", ".kts", ".java"], &mut resolved),
                ImportKind::Scala => self.resolve_jvm(&imp.specifier, &[".scala", ".java"], &mut resolved),
                ImportKind::CSharp => self.resolve_csharp(&imp.specifier, &mut resolved),
                ImportKind::PhpUse => self.resolve_php_use(&imp.specifier, &mut resolved),
                ImportKind::PhpRequire => self.resolve_php_require(file_path, &imp.specifier, &mut resolved),
                ImportKind::RubyRelative => self.resolve_ruby(file_path, &imp.specifier, &mut resolved),
                ImportKind::Dart => self.resolve_dart(file_path, &imp.specifier, &mut resolved),
                ImportKind::CInclude => self.resolve_c_include(file_path, &imp.specifier, &mut resolved),
                ImportKind::Swift => self.resolve_swift(&imp.specifier, &mut resolved),
                ImportKind::Elixir => self.resolve_elixir(&imp.specifier, &mut resolved),
                ImportKind::Lua => self.resolve_lua(file_path, &imp.specifier, &mut resolved),
                ImportKind::Zig => self.resolve_relative_exact(file_path, &imp.specifier, &[".zig"], &mut resolved),
                ImportKind::Solidity => self.resolve_relative_exact(file_path, &imp.specifier, &[".sol"], &mut resolved),
                ImportKind::Proto => self.resolve_proto(file_path, &imp.specifier, &mut resolved),
            }
        }
        resolved.remove(file_path);
        resolved.into_iter().collect()
    }

    fn resolve_js(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        // Strip query/hash suffixes like `?raw` or `?url`
        let spec = spec.split(['?', '#']).next().unwrap_or(spec);
        if spec.is_empty() {
            return;
        }
        // 1. Relative import
        if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
            let base = join_rel(parent_dir(file_path), spec);
            if let Some(found) = self.match_js_candidate(&base) {
                out.insert(found);
            }
            return;
        }

        // 2. tsconfig/jsconfig paths + baseUrl (pick nearest enclosing tsconfig)
        if let Some(cfg) = self.nearest_ts_config(file_path) {
            let base_dir = match &cfg.base_url {
                Some(bu) => join_rel(&cfg.dir, bu),
                None => cfg.dir.clone(),
            };
            for (pattern, targets) in &cfg.paths {
                if let Some(captured) = match_wildcard(pattern, spec) {
                    for target in targets {
                        let expanded = if let Some(star) = captured { target.replacen('*', star, 1) } else { target.clone() };
                        let candidate = join_rel(&base_dir, &expanded);
                        if let Some(found) = self.match_js_candidate(&candidate) {
                            out.insert(found);
                            return;
                        }
                    }
                }
            }
            if cfg.base_url.is_some() {
                let candidate = join_rel(&base_dir, spec);
                if let Some(found) = self.match_js_candidate(&candidate) {
                    out.insert(found);
                    return;
                }
            }
        }

        // 3. Workspace packages (exact name or `<pkg>/subpath`)
        if let Some(pkg) = self.js_workspaces.get(spec) {
            if let Some(entry) = &pkg.entry {
                out.insert(entry.clone());
                return;
            }
        }
        for (pkg_name, pkg) in &self.js_workspaces {
            if let Some(sub) = spec.strip_prefix(pkg_name).and_then(|r| r.strip_prefix('/')) {
                let candidate = join_rel(&pkg.dir, sub);
                if let Some(found) = self.match_js_candidate(&candidate) {
                    out.insert(found);
                    return;
                }
                let src_candidate = join_rel(&join_rel(&pkg.dir, "src"), sub);
                if let Some(found) = self.match_js_candidate(&src_candidate) {
                    out.insert(found);
                    return;
                }
            }
        }
    }

    fn nearest_ts_config(&self, file_path: &str) -> Option<&TsConfig> {
        self.ts_configs
            .iter()
            .filter(|cfg| cfg.dir.is_empty() || file_path.starts_with(&format!("{}/", cfg.dir)))
            .max_by_key(|cfg| cfg.dir.len())
    }

    fn match_js_candidate(&self, base: &str) -> Option<String> {
        let base = base.trim_end_matches('/');
        if base.is_empty() {
            return None;
        }
        if self.files.contains(base) {
            return Some(base.to_string());
        }
        // TypeScript ESM convention: import `./foo.js` resolves to `./foo.ts` or `./foo.tsx`
        for (js_ext, ts_alts) in [(".js", &[".ts", ".tsx"][..]), (".mjs", &[".mts"][..]), (".cjs", &[".cts"][..]), (".jsx", &[".tsx"][..])]
        {
            if let Some(stem) = base.strip_suffix(js_ext) {
                for alt in ts_alts {
                    let cand = format!("{stem}{alt}");
                    if self.files.contains(&cand) {
                        return Some(cand);
                    }
                }
            }
        }
        for ext in JS_EXTS {
            let cand = format!("{base}{ext}");
            if self.files.contains(&cand) {
                return Some(cand);
            }
        }
        for ext in JS_INDEX_EXTS {
            let cand = format!("{base}/index{ext}");
            if self.files.contains(&cand) {
                return Some(cand);
            }
        }
        None
    }

    fn resolve_rust_mod(&self, file_path: &str, mod_name: &str, out: &mut BTreeSet<String>) {
        let dir = parent_dir(file_path);
        let file_name = file_path.rsplit('/').next().unwrap_or(file_path);
        let search_dir = if file_name == "lib.rs" || file_name == "main.rs" || file_name == "mod.rs" {
            dir.to_string()
        } else if let Some(stem) = file_name.strip_suffix(".rs") {
            join_rel(dir, stem)
        } else {
            dir.to_string()
        };

        for cand in [join_rel(&search_dir, &format!("{mod_name}.rs")), join_rel(&search_dir, &format!("{mod_name}/mod.rs"))] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    fn resolve_rust_use(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        let segments: Vec<&str> = spec.split("::").filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return;
        }
        let first = segments[0];

        if first == "crate" {
            let src_dir = self.rust_crate_for_file(file_path).map(|c| c.src_dir.as_str()).unwrap_or("src");
            if let Some(found) = self.match_rust_segments(src_dir, &segments[1..]) {
                out.insert(found);
            }
            return;
        }

        if first == "super" {
            let mut cur_dir = rust_module_dir(file_path);
            let mut idx = 0;
            while idx < segments.len() && segments[idx] == "super" {
                cur_dir = parent_dir(&cur_dir).to_string();
                idx += 1;
            }
            if let Some(found) = self.match_rust_segments(&cur_dir, &segments[idx..]) {
                out.insert(found);
            } else {
                // `super::Symbol` defined in parent's `mod.rs` / `lib.rs` / `<dir>.rs`
                for cand in [format!("{cur_dir}.rs"), join_rel(&cur_dir, "mod.rs"), join_rel(&cur_dir, "lib.rs")] {
                    if self.files.contains(&cand) {
                        out.insert(cand);
                        break;
                    }
                }
            }
            return;
        }

        if first == "self" {
            let cur_dir = rust_module_dir(file_path);
            if let Some(found) = self.match_rust_segments(&cur_dir, &segments[1..]) {
                out.insert(found);
            }
            return;
        }

        // Check workspace member crates
        let norm = first.replace('-', "_");
        if let Some(krate) = self.rust_crates.iter().find(|c| c.name == norm) {
            if let Some(found) = self.match_rust_segments(&krate.src_dir, &segments[1..]) {
                out.insert(found);
            } else if let Some(entry) = &krate.entry {
                out.insert(entry.clone());
            }
        }
    }

    fn rust_crate_for_file(&self, file_path: &str) -> Option<&RustCrate> {
        self.rust_crates.iter().filter(|c| c.dir.is_empty() || file_path.starts_with(&format!("{}/", c.dir))).max_by_key(|c| c.dir.len())
    }

    fn match_rust_segments(&self, base_dir: &str, segments: &[&str]) -> Option<String> {
        // Walk longest prefix down to 1 segment so `crate::a::b::TypeName` resolves to `src/a/b.rs` or `src/a/b/mod.rs`.
        for len in (1..=segments.len()).rev() {
            let sub = segments[..len].join("/");
            for cand in [join_rel(base_dir, &format!("{sub}.rs")), join_rel(base_dir, &format!("{sub}/mod.rs"))] {
                if self.files.contains(&cand) {
                    return Some(cand);
                }
            }
        }
        None
    }

    fn resolve_python(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        let dots = spec.chars().take_while(|&c| c == '.').count();
        let rest = &spec[dots..];
        let segments: Vec<&str> = rest.split('.').filter(|s| !s.is_empty()).collect();

        if dots > 0 {
            let mut base = parent_dir(file_path).to_string();
            for _ in 1..dots {
                base = parent_dir(&base).to_string();
            }
            if let Some(found) = self.match_python_segments(&base, &segments) {
                out.insert(found);
            } else if segments.is_empty() {
                let init = join_rel(&base, "__init__.py");
                if self.files.contains(&init) {
                    out.insert(init);
                }
            }
            return;
        }

        // Absolute package import: check repo root and `src/`
        for root_prefix in ["", "src"] {
            if let Some(found) = self.match_python_segments(root_prefix, &segments) {
                out.insert(found);
                return;
            }
        }
    }

    fn match_python_segments(&self, base_dir: &str, segments: &[&str]) -> Option<String> {
        for len in (1..=segments.len()).rev() {
            let sub = segments[..len].join("/");
            for cand in [
                join_rel(base_dir, &format!("{sub}.py")),
                join_rel(base_dir, &format!("{sub}/__init__.py")),
                join_rel(base_dir, &format!("{sub}.pyi")),
            ] {
                if self.files.contains(&cand) {
                    return Some(cand);
                }
            }
        }
        None
    }

    fn resolve_go(&self, _file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        // Match longest go.mod module prefix
        let Some(gomod) = self
            .go_modules
            .iter()
            .filter(|m| spec == m.module_path || spec.starts_with(&format!("{}/", m.module_path)))
            .max_by_key(|m| m.module_path.len())
        else {
            return;
        };

        let rel_pkg = spec.strip_prefix(&gomod.module_path).unwrap_or("").trim_start_matches('/');
        let pkg_dir = if rel_pkg.is_empty() { gomod.dir.clone() } else { join_rel(&gomod.dir, rel_pkg) };

        if let Some(entries) = self.dir_files.get(&pkg_dir) {
            for f in entries {
                if f.ends_with(".go") && !f.ends_with("_test.go") {
                    out.insert(f.clone());
                }
            }
        }
    }

    fn resolve_jvm(&self, spec: &str, exts: &[&str], out: &mut BTreeSet<String>) {
        if let Some(pkg) = spec.strip_suffix(".*") {
            let dir_suffix = pkg.replace('.', "/");
            let slash_suffix = format!("/{dir_suffix}");
            for f in &self.jvm_files {
                if !exts.iter().any(|e| f.ends_with(e)) {
                    continue;
                }
                let dir = parent_dir(f);
                if dir == dir_suffix || dir.ends_with(&slash_suffix) {
                    out.insert(f.clone());
                }
            }
            return;
        }

        let parts: Vec<&str> = spec.split('.').filter(|s| !s.is_empty()).collect();
        // Try exact class path (`com/foo/Bar.java`) and then parent (for static member `com/foo/Bar.baz`)
        for len in (1..=parts.len()).rev().take(2) {
            let rel = parts[..len].join("/");
            for ext in exts {
                let exact = format!("{rel}{ext}");
                let suffix = format!("/{exact}");
                let mut matched = false;
                for f in &self.jvm_files {
                    if f == &exact || f.ends_with(&suffix) {
                        out.insert(f.clone());
                        matched = true;
                    }
                }
                if matched {
                    return;
                }
            }
        }
    }

    fn resolve_csharp(&self, spec: &str, out: &mut BTreeSet<String>) {
        let parts: Vec<&str> = spec.split('.').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            return;
        }
        // Match namespace directory suffix (e.g. `MyApp.Services` -> `Services/*.cs` or `MyApp/Services/*.cs`)
        // Require matching at least 2 segments if available, or exact single-segment dir/file.
        let full_dir = parts.join("/");
        let tail_dir = if parts.len() >= 2 { parts[1..].join("/") } else { full_dir.clone() };
        let full_suffix = format!("/{full_dir}");
        let tail_suffix = format!("/{tail_dir}");

        let mut matched = false;
        for f in &self.cs_files {
            let dir = parent_dir(f);
            if dir == full_dir || dir.ends_with(&full_suffix) {
                out.insert(f.clone());
                matched = true;
            }
        }
        if matched {
            return;
        }
        if tail_dir != full_dir {
            for f in &self.cs_files {
                let dir = parent_dir(f);
                if dir == tail_dir || dir.ends_with(&tail_suffix) {
                    out.insert(f.clone());
                    matched = true;
                }
            }
        }
        if matched {
            return;
        }
        // Static class import `using static MyApp.Services.Auth;` -> `.../Auth.cs`
        let exact_file = format!("{full_dir}.cs");
        let tail_file = format!("{tail_dir}.cs");
        for f in &self.cs_files {
            if f == &exact_file || f.ends_with(&format!("/{exact_file}")) || f == &tail_file || f.ends_with(&format!("/{tail_file}")) {
                out.insert(f.clone());
            }
        }
    }

    fn resolve_php_use(&self, spec: &str, out: &mut BTreeSet<String>) {
        let spec = spec.trim_start_matches('\\');
        for psr in &self.php_psr4 {
            if let Some(rest) = spec.strip_prefix(&psr.prefix) {
                let rel = format!("{}.php", rest.replace('\\', "/"));
                let cand = join_rel(&psr.dir, &rel);
                if self.files.contains(&cand) {
                    out.insert(cand);
                    return;
                }
            }
        }
    }

    fn resolve_php_require(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        for cand in [join_rel(parent_dir(file_path), spec), normalize_path(spec)] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    fn resolve_ruby(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        let base = join_rel(parent_dir(file_path), spec);
        for cand in [base.clone(), format!("{base}.rb")] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    fn resolve_dart(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        if spec.starts_with("dart:") {
            return;
        }
        if let Some(pkg_rest) = spec.strip_prefix("package:") {
            if let Some((pkg_name, rel_path)) = pkg_rest.split_once('/') {
                if let Some(pkg) = self.dart_pkgs.iter().find(|p| p.name == pkg_name) {
                    let cand = join_rel(&join_rel(&pkg.dir, "lib"), rel_path);
                    if self.files.contains(&cand) {
                        out.insert(cand);
                    }
                }
            }
            return;
        }
        let cand = join_rel(parent_dir(file_path), spec);
        if self.files.contains(&cand) {
            out.insert(cand);
        }
    }

    fn resolve_c_include(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        let dir = parent_dir(file_path);
        for cand in [join_rel(dir, spec), normalize_path(spec), join_rel("include", spec), join_rel("src", spec)] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    fn resolve_swift(&self, module: &str, out: &mut BTreeSet<String>) {
        let prefixes = [format!("Sources/{module}/"), format!("{module}/")];
        for f in &self.swift_files {
            if prefixes.iter().any(|p| f.starts_with(p)) {
                out.insert(f.clone());
            }
        }
    }

    fn resolve_elixir(&self, spec: &str, out: &mut BTreeSet<String>) {
        let snake = spec.split('.').map(camel_to_snake).collect::<Vec<_>>().join("/");
        for cand in [format!("lib/{snake}.ex"), format!("{snake}.ex")] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    fn resolve_lua(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        let rel = spec.replace('.', "/");
        for prefix in [parent_dir(file_path), "", "lua", "src"] {
            for cand in [join_rel(prefix, &format!("{rel}.lua")), join_rel(prefix, &format!("{rel}/init.lua"))] {
                if self.files.contains(&cand) {
                    out.insert(cand);
                    return;
                }
            }
        }
    }

    fn resolve_relative_exact(&self, file_path: &str, spec: &str, exts: &[&str], out: &mut BTreeSet<String>) {
        let base = join_rel(parent_dir(file_path), spec);
        if self.files.contains(&base) {
            out.insert(base);
            return;
        }
        for ext in exts {
            let cand = format!("{base}{ext}");
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
        let from_root = normalize_path(spec);
        if self.files.contains(&from_root) {
            out.insert(from_root);
        }
    }

    fn resolve_proto(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        for cand in [normalize_path(spec), join_rel("proto", spec), join_rel(parent_dir(file_path), spec)] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Config loaders
// ---------------------------------------------------------------------------

fn load_ts_configs(root: &Path, repo_files: &BTreeSet<String>) -> Vec<TsConfig> {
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

fn load_js_workspaces(root: &Path, repo_files: &BTreeSet<String>, file_set: &HashSet<String>) -> HashMap<String, WorkspacePkg> {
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

fn workspace_pattern_matches(pattern: &str, pkg_dir: &str) -> bool {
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

fn find_js_pkg_entry(pkg_dir: &str, pkg_json: &serde_json::Value, file_set: &HashSet<String>) -> Option<String> {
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

fn load_rust_crates(root: &Path, repo_files: &BTreeSet<String>, file_set: &HashSet<String>) -> Vec<RustCrate> {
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

fn parse_cargo_package_name(toml_text: &str) -> Option<String> {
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

fn load_go_modules(root: &Path, repo_files: &BTreeSet<String>) -> Vec<GoModule> {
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

fn load_php_psr4(root: &Path, repo_files: &BTreeSet<String>) -> Vec<PhpPsr4> {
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

fn load_dart_pkgs(root: &Path, repo_files: &BTreeSet<String>) -> Vec<DartPkg> {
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

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

fn rust_module_dir(file_path: &str) -> String {
    let dir = parent_dir(file_path);
    let name = file_path.rsplit('/').next().unwrap_or(file_path);
    if name == "lib.rs" || name == "main.rs" || name == "mod.rs" {
        dir.to_string()
    } else if let Some(stem) = name.strip_suffix(".rs") {
        join_rel(dir, stem)
    } else {
        dir.to_string()
    }
}

fn join_rel(base: &str, rel: &str) -> String {
    let combined = if base.is_empty() {
        rel.to_string()
    } else if rel.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{rel}")
    };
    normalize_path(&combined)
}

fn normalize_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut stack: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

fn match_wildcard<'a>(pattern: &str, text: &'a str) -> Option<Option<&'a str>> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        if text.starts_with(prefix) && text.ends_with(suffix) && text.len() >= prefix.len() + suffix.len() {
            return Some(Some(&text[prefix.len()..text.len() - suffix.len()]));
        }
        None
    } else if pattern == text {
        Some(None)
    } else {
        None
    }
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Strips `//`, `/* ... */` comments and trailing commas from JSONC (`tsconfig.json`).
fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            no_comments.push('"');
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                no_comments.push(c as char);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    no_comments.push(bytes[i] as char);
                    i += 1;
                } else if c == b'"' {
                    break;
                }
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        let start = i;
        i += 1;
        while i < bytes.len() && !input.is_char_boundary(i) {
            i += 1;
        }
        no_comments.push_str(&input[start..i]);
    }

    // Remove trailing commas before `}` or `]` outside strings.
    let nb = no_comments.as_bytes();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    let mut in_str = false;
    while j < nb.len() {
        let b = nb[j];
        if in_str {
            out.push(b as char);
            j += 1;
            if b == b'\\' && j < nb.len() {
                out.push(nb[j] as char);
                j += 1;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            j += 1;
            continue;
        }
        if b == b',' {
            let mut k = j + 1;
            while k < nb.len() && nb[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nb.len() && (nb[k] == b'}' || nb[k] == b']') {
                j += 1;
                continue;
            }
        }
        let start = j;
        j += 1;
        while j < nb.len() && !no_comments.is_char_boundary(j) {
            j += 1;
        }
        out.push_str(&no_comments[start..j]);
    }
    out
}

/// Helper to build a sorted map of file -> resolved imports for an entire file list.
pub fn resolve_all_imports(
    root: &Path,
    repo_files: &BTreeSet<String>,
    sources: &BTreeMap<String, (Lang, String)>,
) -> BTreeMap<String, Vec<String>> {
    let resolver = ImportResolver::new(root, repo_files);
    let mut out = BTreeMap::new();
    for (path, (lang, src)) in sources {
        out.insert(path.clone(), resolver.resolve_file_imports(*lang, path, src));
    }
    out
}
