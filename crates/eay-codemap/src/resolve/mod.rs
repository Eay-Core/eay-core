//! Ecosystem-aware import resolution from raw specifiers to repository-relative file paths.
//!
//! Unresolved or external imports are always skipped — never guessed.

use crate::imports::{extract_raw_imports, ImportKind, RawImport};
use crate::Lang;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

mod configs;
mod languages;
mod paths;
use configs::*;
use paths::*;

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
