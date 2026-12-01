//! Multi-language symbol and import extraction for Project Cortex.
//!
//! Exposes [`language_for`] and [`extract_symbols`] across 35+ languages (31 tree-sitter grammars,
//! Vue `<script>` delegation, and lightweight line-pattern parsers for SQL, OCaml and Julia).

mod grammars;
mod imports;
mod patterns;
mod resolve;
mod symbols;

pub use imports::{extract_raw_imports, ImportKind, RawImport};
pub use resolve::{resolve_all_imports, ImportResolver};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    Java,
    Kotlin,
    C,
    Cpp,
    CSharp,
    Php,
    Ruby,
    Swift,
    Dart,
    Scala,
    Lua,
    Elixir,
    Bash,
    Zig,
    Haskell,
    R,
    Markdown,
    Html,
    Css,
    Json,
    Yaml,
    Toml,
    Hcl,
    Svelte,
    Solidity,
    Proto,
    Sql,
    OCaml,
    Julia,
    Vue,
}

impl Lang {
    pub fn name(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::TypeScript | Lang::Tsx => "typescript",
            Lang::JavaScript => "javascript",
            Lang::Python => "python",
            Lang::Go => "go",
            Lang::Java => "java",
            Lang::Kotlin => "kotlin",
            Lang::C => "c",
            Lang::Cpp => "cpp",
            Lang::CSharp => "csharp",
            Lang::Php => "php",
            Lang::Ruby => "ruby",
            Lang::Swift => "swift",
            Lang::Dart => "dart",
            Lang::Scala => "scala",
            Lang::Lua => "lua",
            Lang::Elixir => "elixir",
            Lang::Bash => "bash",
            Lang::Zig => "zig",
            Lang::Haskell => "haskell",
            Lang::R => "r",
            Lang::Markdown => "markdown",
            Lang::Html => "html",
            Lang::Css => "css",
            Lang::Json => "json",
            Lang::Yaml => "yaml",
            Lang::Toml => "toml",
            Lang::Hcl => "hcl",
            Lang::Svelte => "svelte",
            Lang::Solidity => "solidity",
            Lang::Proto => "proto",
            Lang::Sql => "sql",
            Lang::OCaml => "ocaml",
            Lang::Julia => "julia",
            Lang::Vue => "vue",
        }
    }
}

pub fn language_for(path: &str) -> Option<Lang> {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let ext = file_name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(match ext.as_str() {
        "rs" => Lang::Rust,
        "ts" | "mts" | "cts" => Lang::TypeScript,
        "tsx" => Lang::Tsx,
        "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
        "py" | "pyi" => Lang::Python,
        "go" => Lang::Go,
        "java" => Lang::Java,
        "kt" | "kts" => Lang::Kotlin,
        "c" | "h" => Lang::C,
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Lang::Cpp,
        "cs" => Lang::CSharp,
        "php" => Lang::Php,
        "rb" => Lang::Ruby,
        "swift" => Lang::Swift,
        "dart" => Lang::Dart,
        "scala" | "sc" => Lang::Scala,
        "lua" => Lang::Lua,
        "ex" | "exs" => Lang::Elixir,
        "sh" | "bash" | "zsh" => Lang::Bash,
        "zig" => Lang::Zig,
        "hs" => Lang::Haskell,
        "r" => Lang::R,
        "md" | "mdx" => Lang::Markdown,
        "html" | "htm" => Lang::Html,
        "css" => Lang::Css,
        "json" | "jsonc" => Lang::Json,
        "yaml" | "yml" => Lang::Yaml,
        "toml" => Lang::Toml,
        "tf" | "tfvars" | "hcl" => Lang::Hcl,
        "svelte" => Lang::Svelte,
        "sol" => Lang::Solidity,
        "proto" => Lang::Proto,
        "sql" => Lang::Sql,
        "ml" | "mli" => Lang::OCaml,
        "jl" => Lang::Julia,
        "vue" => Lang::Vue,
        _ => return None,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// fn, struct, enum, trait, impl, mod, type, const, class, interface, method, heading, etc.
    pub kind: String,
    /// 1-based line of the declaration.
    pub line: u32,
    /// Enclosing impl/class/module name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

pub fn extract_symbols(lang: Lang, source: &str) -> Vec<Symbol> {
    symbols::extract_symbols_inner(lang, source)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(syms: &[Symbol], name: &str, line: u32) -> bool {
        syms.iter().any(|s| s.name == name && s.line == line)
    }

    #[test]
    fn language_detection_covers_all_extensions() {
        let cases = [
            ("a/b.rs", Some(Lang::Rust)),
            ("x.ts", Some(Lang::TypeScript)),
            ("x.TSX", Some(Lang::Tsx)),
            ("x.mjs", Some(Lang::JavaScript)),
            ("a.py", Some(Lang::Python)),
            ("a.go", Some(Lang::Go)),
            ("A.java", Some(Lang::Java)),
            ("A.kt", Some(Lang::Kotlin)),
            ("a.c", Some(Lang::C)),
            ("a.cpp", Some(Lang::Cpp)),
            ("A.cs", Some(Lang::CSharp)),
            ("a.php", Some(Lang::Php)),
            ("a.rb", Some(Lang::Ruby)),
            ("A.swift", Some(Lang::Swift)),
            ("a.dart", Some(Lang::Dart)),
            ("A.scala", Some(Lang::Scala)),
            ("a.lua", Some(Lang::Lua)),
            ("a.ex", Some(Lang::Elixir)),
            ("a.sh", Some(Lang::Bash)),
            ("a.zig", Some(Lang::Zig)),
            ("A.hs", Some(Lang::Haskell)),
            ("a.R", Some(Lang::R)),
            ("README.md", Some(Lang::Markdown)),
            ("index.html", Some(Lang::Html)),
            ("style.css", Some(Lang::Css)),
            ("pkg.json", Some(Lang::Json)),
            ("ci.yml", Some(Lang::Yaml)),
            ("Cargo.toml", Some(Lang::Toml)),
            ("main.tf", Some(Lang::Hcl)),
            ("App.svelte", Some(Lang::Svelte)),
            ("Token.sol", Some(Lang::Solidity)),
            ("api.proto", Some(Lang::Proto)),
            ("schema.sql", Some(Lang::Sql)),
            ("main.ml", Some(Lang::OCaml)),
            ("model.jl", Some(Lang::Julia)),
            ("App.vue", Some(Lang::Vue)),
            ("Makefile", None),
        ];
        for (path, expected) in cases {
            assert_eq!(language_for(path), expected, "path={path}");
        }
    }

    #[test]
    fn extracts_top_level_symbols_with_line_numbers_for_every_language() {
        let fixtures: Vec<(Lang, &str, &str, u32)> = vec![
            (Lang::Rust, "pub struct Engine;\npub fn start() {}\n", "start", 2),
            (Lang::TypeScript, "export interface Props { a: string }\nexport const load = () => 1;\n", "load", 2),
            (Lang::Tsx, "export function View() { return <div/>; }\n", "View", 1),
            (Lang::JavaScript, "class Store {\n  save() {}\n}\nfunction boot() {}\n", "boot", 4),
            (Lang::Python, "class Job:\n    def run(self):\n        pass\n\ndef main():\n    pass\n", "main", 5),
            (Lang::Go, "package main\n\ntype Config struct{}\n\nfunc Serve() {}\n", "Serve", 5),
            (Lang::Java, "public class App {\n  public void run() {}\n}\n", "App", 1),
            (Lang::Kotlin, "class Service {\n  fun start() {}\n}\n\nfun main() {}\n", "main", 5),
            (Lang::C, "struct Node { int v; };\nint compute(int x) { return x; }\n", "compute", 2),
            (Lang::Cpp, "class Engine {\npublic:\n  void tick() {}\n};\nint run_app() { return 0; }\n", "run_app", 5),
            (Lang::CSharp, "namespace Demo {\n  public class Worker {\n    public void Run() {}\n  }\n}\n", "Worker", 2),
            (Lang::Php, "<?php\nclass Router {\n  public function dispatch() {}\n}\nfunction helper() {}\n", "helper", 5),
            (Lang::Ruby, "module Auth\n  def verify\n  end\nend\n", "Auth", 1),
            (Lang::Swift, "class Session {\n  func refresh() {}\n}\nfunc boot() {}\n", "boot", 4),
            (Lang::Dart, "class Client {\n  void fetch() {}\n}\nvoid main() {}\n", "Client", 1),
            (Lang::Scala, "object Main {\n  def run(): Unit = ()\n}\n", "Main", 1),
            (Lang::Lua, "function greet(name)\n  return name\nend\n", "greet", 1),
            (Lang::Elixir, "defmodule App do\n  def start() do\n    :ok\n  end\nend\n", "App", 1),
            (Lang::Bash, "#!/usr/bin/env bash\ndeploy_app() {\n  echo ok\n}\n", "deploy_app", 2),
            (Lang::Zig, "const std = @import(\"std\");\npub fn init() void {}\n", "init", 2),
            (Lang::Haskell, "module Main where\n\nadd :: Int -> Int -> Int\nadd x y = x + y\n", "add", 3),
            (Lang::R, "compute <- function(x) {\n  x + 1\n}\n", "compute", 1),
            (Lang::Markdown, "# Overview\n\n## Architecture\n", "Architecture", 3),
            (Lang::Html, "<html><body><main id=\"app-root\"></main></body></html>\n", "#app-root", 1),
            (Lang::Css, ".header {\n  color: red;\n}\n", ".header", 1),
            (Lang::Json, "{\n  \"name\": \"eay\",\n  \"version\": \"1.0\"\n}\n", "version", 3),
            (Lang::Yaml, "name: ci\njobs:\n  test: {}\n", "jobs", 2),
            (Lang::Toml, "[package]\nname = \"demo\"\n", "package", 1),
            (Lang::Hcl, "resource \"aws_s3_bucket\" \"logs\" {\n  bucket = \"x\"\n}\n", "aws_s3_bucket.logs", 1),
            (Lang::Svelte, "<script lang=\"ts\">\nexport function openModal() {}\n</script>\n<div/>\n", "openModal", 2),
            (Lang::Solidity, "pragma solidity ^0.8.0;\ncontract Vault {\n  function deposit() public {}\n}\n", "Vault", 2),
            (
                Lang::Proto,
                "syntax = \"proto3\";\nmessage User {\n  string id = 1;\n}\nservice Auth {\n  rpc Login(User) returns (User);\n}\n",
                "User",
                2,
            ),
            (
                Lang::Sql,
                "-- schema\nCREATE TABLE IF NOT EXISTS users (id INT);\nCREATE VIEW active_users AS SELECT * FROM users;\n",
                "users",
                2,
            ),
            (Lang::OCaml, "type user = { id : int }\nlet greet name = name\n", "greet", 2),
            (Lang::Julia, "module Math\nstruct Point\n  x::Float64\nend\nfunction norm(p)\n  p.x\nend\nend\n", "norm", 5),
            (
                Lang::Vue,
                "<template><div/></template>\n<script setup lang=\"ts\">\nexport function submitForm() {}\n</script>\n",
                "submitForm",
                3,
            ),
        ];

        let mut failures = Vec::new();
        for (lang, src, expected_name, expected_line) in fixtures {
            let syms = extract_symbols(lang, src);
            if !has(&syms, expected_name, expected_line) {
                let sexp = grammars::grammar(lang)
                    .and_then(|g| {
                        let mut p = tree_sitter::Parser::new();
                        p.set_language(&g).ok()?;
                        p.parse(src, None).map(|t| t.root_node().to_sexp())
                    })
                    .unwrap_or_default();
                failures.push(format!("lang={lang:?} expected ({expected_name} @ {expected_line}), got={syms:?}\n  sexp={sexp}"));
            }
        }
        assert!(failures.is_empty(), "Failed fixtures:\n{}", failures.join("\n"));
    }

    fn make_repo(entries: &[(&str, &str)]) -> (tempfile::TempDir, std::collections::BTreeSet<String>) {
        let dir = tempfile::tempdir().unwrap();
        let mut files = std::collections::BTreeSet::new();
        for (rel, content) in entries {
            let full = dir.path().join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&full, content).unwrap();
            files.insert((*rel).to_string());
        }
        (dir, files)
    }

    #[test]
    fn resolves_js_ts_relative_tsconfig_paths_baseurl_and_workspaces() {
        let (dir, files) = make_repo(&[
            ("package.json", r#"{ "name": "mono", "workspaces": ["packages/*"] }"#),
            (
                "tsconfig.json",
                r#"{
                    // comment in jsonc
                    "compilerOptions": {
                        "baseUrl": ".",
                        "paths": {
                            "@/*": ["src/*"],
                        },
                    }
                }"#,
            ),
            ("packages/shared/package.json", r#"{ "name": "@mono/shared", "main": "src/index.ts" }"#),
            ("packages/shared/src/index.ts", "export const VERSION = 1;\n"),
            ("src/utils/index.ts", "export const ok = true;\n"),
            ("src/lib/auth.ts", "export function login() {}\n"),
            ("src/base_helper.ts", "export const base = 1;\n"),
            (
                "src/app.ts",
                r#"
                    import { ok } from "./utils";
                    import { login } from "@/lib/auth";
                    import { base } from "src/base_helper";
                    import { VERSION } from "@mono/shared";
                    import React from "react";
                    import missing from "./does-not-exist";
                "#,
            ),
        ]);
        let resolver = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("src/app.ts")).unwrap();
        let imports = resolver.resolve_file_imports(Lang::TypeScript, "src/app.ts", &src);
        assert_eq!(imports, vec!["packages/shared/src/index.ts", "src/base_helper.ts", "src/lib/auth.ts", "src/utils/index.ts",]);
    }

    #[test]
    fn resolves_rust_mod_crate_super_and_workspace_crates() {
        let (dir, files) = make_repo(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"crates/core\", \"crates/app\"]\n"),
            ("crates/core/Cargo.toml", "[package]\nname = \"my-core\"\n"),
            ("crates/core/src/lib.rs", "pub mod auth;\n"),
            ("crates/core/src/auth.rs", "pub fn verify() {}\n"),
            ("crates/app/Cargo.toml", "[package]\nname = \"my-app\"\n"),
            ("crates/app/src/lib.rs", "pub mod routes;\npub mod config;\n"),
            ("crates/app/src/config.rs", "pub struct Cfg;\n"),
            ("crates/app/src/routes/mod.rs", "pub mod users;\n"),
            (
                "crates/app/src/routes/users.rs",
                r#"
                    use crate::config::Cfg;
                    use super::mod_helper;
                    use my_core::auth::verify;
                    use serde::Serialize;
                    use nonexistent::Thing;
                "#,
            ),
            ("crates/app/src/routes/mod_helper.rs", "pub fn h() {}\n"),
        ]);
        let resolver = ImportResolver::new(dir.path(), &files);

        let lib_src = std::fs::read_to_string(dir.path().join("crates/app/src/lib.rs")).unwrap();
        assert_eq!(
            resolver.resolve_file_imports(Lang::Rust, "crates/app/src/lib.rs", &lib_src),
            vec!["crates/app/src/config.rs", "crates/app/src/routes/mod.rs"]
        );

        let users_src = std::fs::read_to_string(dir.path().join("crates/app/src/routes/users.rs")).unwrap();
        assert_eq!(
            resolver.resolve_file_imports(Lang::Rust, "crates/app/src/routes/users.rs", &users_src),
            vec!["crates/app/src/config.rs", "crates/app/src/routes/mod_helper.rs", "crates/core/src/auth.rs",]
        );
    }

    #[test]
    fn resolves_python_relative_and_src_packages() {
        let (dir, files) = make_repo(&[
            ("src/myapp/__init__.py", ""),
            ("src/myapp/db.py", "def connect(): pass\n"),
            ("src/myapp/api/__init__.py", ""),
            ("src/myapp/api/utils.py", "def fmt(): pass\n"),
            (
                "src/myapp/api/routes.py",
                r#"
                    import os
                    import requests
                    from . import utils
                    from ..db import connect
                    import myapp.db
                "#,
            ),
        ]);
        let resolver = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("src/myapp/api/routes.py")).unwrap();
        assert_eq!(
            resolver.resolve_file_imports(Lang::Python, "src/myapp/api/routes.py", &src),
            vec!["src/myapp/api/utils.py", "src/myapp/db.py"]
        );
    }

    #[test]
    fn resolves_go_java_kotlin_csharp_php_ruby_dart_c_ecosystems() {
        // Go
        let (dir, files) = make_repo(&[
            ("go.mod", "module github.com/acme/demo\n\ngo 1.22\n"),
            ("internal/auth/auth.go", "package auth\n"),
            ("internal/auth/auth_test.go", "package auth\n"),
            ("cmd/main.go", "package main\nimport (\n  \"fmt\"\n  \"github.com/acme/demo/internal/auth\"\n  \"github.com/other/ext\"\n)\n"),
        ]);
        let r = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("cmd/main.go")).unwrap();
        assert_eq!(r.resolve_file_imports(Lang::Go, "cmd/main.go", &src), vec!["internal/auth/auth.go"]);

        // Java + Kotlin
        let (dir, files) = make_repo(&[
            ("src/main/java/com/acme/User.java", "package com.acme;\nclass User {}\n"),
            ("src/main/kotlin/com/acme/App.kt", "package com.acme\nimport com.acme.User\nimport java.util.List\n"),
        ]);
        let r = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("src/main/kotlin/com/acme/App.kt")).unwrap();
        assert_eq!(r.resolve_file_imports(Lang::Kotlin, "src/main/kotlin/com/acme/App.kt", &src), vec!["src/main/java/com/acme/User.java"]);

        // C#
        let (dir, files) = make_repo(&[
            ("Services/AuthService.cs", "namespace MyApp.Services { class AuthService {} }\n"),
            ("Controllers/Home.cs", "using System;\nusing MyApp.Services;\n"),
        ]);
        let r = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("Controllers/Home.cs")).unwrap();
        assert_eq!(r.resolve_file_imports(Lang::CSharp, "Controllers/Home.cs", &src), vec!["Services/AuthService.cs"]);

        // PHP PSR-4
        let (dir, files) = make_repo(&[
            ("composer.json", r#"{ "autoload": { "psr-4": { "App\\": "src/" } } }"#),
            ("src/Services/Auth.php", "<?php\nclass Auth {}\n"),
            ("src/index.php", "<?php\nuse App\\Services\\Auth;\nuse Vendor\\External\\Lib;\n"),
        ]);
        let r = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("src/index.php")).unwrap();
        assert_eq!(r.resolve_file_imports(Lang::Php, "src/index.php", &src), vec!["src/Services/Auth.php"]);

        // Ruby
        let (dir, files) =
            make_repo(&[("lib/helper.rb", "module Helper; end\n"), ("lib/app.rb", "require 'json'\nrequire_relative 'helper'\n")]);
        let r = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("lib/app.rb")).unwrap();
        assert_eq!(r.resolve_file_imports(Lang::Ruby, "lib/app.rb", &src), vec!["lib/helper.rb"]);

        // Dart
        let (dir, files) = make_repo(&[
            ("pubspec.yaml", "name: my_flutter_app\n"),
            ("lib/utils/fmt.dart", "String fmt() => '';\n"),
            ("lib/main.dart", "import 'dart:async';\nimport 'package:http/http.dart';\nimport 'package:my_flutter_app/utils/fmt.dart';\n"),
        ]);
        let r = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("lib/main.dart")).unwrap();
        assert_eq!(r.resolve_file_imports(Lang::Dart, "lib/main.dart", &src), vec!["lib/utils/fmt.dart"]);

        // C/C++
        let (dir, files) = make_repo(&[
            ("include/math_util.h", "int add(int a, int b);\n"),
            ("src/main.c", "#include <stdio.h>\n#include \"math_util.h\"\n#include \"missing.h\"\n"),
        ]);
        let r = ImportResolver::new(dir.path(), &files);
        let src = std::fs::read_to_string(dir.path().join("src/main.c")).unwrap();
        assert_eq!(r.resolve_file_imports(Lang::C, "src/main.c", &src), vec!["include/math_util.h"]);
    }
}
