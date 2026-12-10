use super::*;
use std::collections::BTreeSet;

impl ImportResolver {
    pub(super) fn resolve_js(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn nearest_ts_config(&self, file_path: &str) -> Option<&TsConfig> {
        self.ts_configs
            .iter()
            .filter(|cfg| cfg.dir.is_empty() || file_path.starts_with(&format!("{}/", cfg.dir)))
            .max_by_key(|cfg| cfg.dir.len())
    }

    pub(super) fn match_js_candidate(&self, base: &str) -> Option<String> {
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

    pub(super) fn resolve_rust_mod(&self, file_path: &str, mod_name: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_rust_use(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn rust_crate_for_file(&self, file_path: &str) -> Option<&RustCrate> {
        self.rust_crates.iter().filter(|c| c.dir.is_empty() || file_path.starts_with(&format!("{}/", c.dir))).max_by_key(|c| c.dir.len())
    }

    pub(super) fn match_rust_segments(&self, base_dir: &str, segments: &[&str]) -> Option<String> {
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

    pub(super) fn resolve_python(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn match_python_segments(&self, base_dir: &str, segments: &[&str]) -> Option<String> {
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

    pub(super) fn resolve_go(&self, _file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_jvm(&self, spec: &str, exts: &[&str], out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_csharp(&self, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_php_use(&self, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_php_require(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        for cand in [join_rel(parent_dir(file_path), spec), normalize_path(spec)] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    pub(super) fn resolve_ruby(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        let base = join_rel(parent_dir(file_path), spec);
        for cand in [base.clone(), format!("{base}.rb")] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    pub(super) fn resolve_dart(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_c_include(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
        let dir = parent_dir(file_path);
        for cand in [join_rel(dir, spec), normalize_path(spec), join_rel("include", spec), join_rel("src", spec)] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    pub(super) fn resolve_swift(&self, module: &str, out: &mut BTreeSet<String>) {
        let prefixes = [format!("Sources/{module}/"), format!("{module}/")];
        for f in &self.swift_files {
            if prefixes.iter().any(|p| f.starts_with(p)) {
                out.insert(f.clone());
            }
        }
    }

    pub(super) fn resolve_elixir(&self, spec: &str, out: &mut BTreeSet<String>) {
        let snake = spec.split('.').map(camel_to_snake).collect::<Vec<_>>().join("/");
        for cand in [format!("lib/{snake}.ex"), format!("{snake}.ex")] {
            if self.files.contains(&cand) {
                out.insert(cand);
                return;
            }
        }
    }

    pub(super) fn resolve_lua(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_relative_exact(&self, file_path: &str, spec: &str, exts: &[&str], out: &mut BTreeSet<String>) {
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

    pub(super) fn resolve_proto(&self, file_path: &str, spec: &str, out: &mut BTreeSet<String>) {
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
