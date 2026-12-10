//! Lightweight raw import specifier extraction across supported ecosystems.
//!
//! Resolution to concrete repository files happens in [`crate::resolve`].

use crate::Lang;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImportKind {
    JsModule,
    RustMod,
    RustUse,
    Python,
    Go,
    Java,
    Kotlin,
    CSharp,
    PhpUse,
    PhpRequire,
    RubyRelative,
    Dart,
    CInclude,
    Swift,
    Scala,
    Elixir,
    Lua,
    Zig,
    Solidity,
    Proto,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RawImport {
    pub specifier: String,
    pub kind: ImportKind,
}

impl RawImport {
    fn new(kind: ImportKind, specifier: impl Into<String>) -> Self {
        Self { specifier: specifier.into(), kind }
    }
}

/// Extracts raw import specifiers from source text for a given language.
pub fn extract_raw_imports(lang: Lang, source: &str) -> Vec<RawImport> {
    match lang {
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => extract_js_imports(source),
        Lang::Vue | Lang::Svelte => {
            let mut out = Vec::new();
            for block in extract_script_blocks(source) {
                out.extend(extract_js_imports(&block));
            }
            out
        }
        Lang::Rust => extract_rust_imports(source),
        Lang::Python => extract_python_imports(source),
        Lang::Go => extract_go_imports(source),
        Lang::Java => extract_jvm_imports(source, ImportKind::Java),
        Lang::Kotlin => extract_jvm_imports(source, ImportKind::Kotlin),
        Lang::CSharp => extract_csharp_imports(source),
        Lang::Php => extract_php_imports(source),
        Lang::Ruby => extract_ruby_imports(source),
        Lang::Dart => extract_dart_imports(source),
        Lang::C | Lang::Cpp => extract_c_includes(source),
        Lang::Swift => extract_swift_imports(source),
        Lang::Scala => extract_scala_imports(source),
        Lang::Elixir => extract_elixir_imports(source),
        Lang::Lua => extract_lua_imports(source),
        Lang::Zig => extract_zig_imports(source),
        Lang::Solidity => extract_solidity_imports(source),
        Lang::Proto => extract_proto_imports(source),
        _ => Vec::new(),
    }
}

fn extract_script_blocks(source: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let lower = source.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(start_rel) = lower[cursor..].find("<script") {
        let tag_start = cursor + start_rel;
        let Some(open_end_rel) = lower[tag_start..].find('>') else { break };
        let body_start = tag_start + open_end_rel + 1;
        let Some(close_rel) = lower[body_start..].find("</script>") else { break };
        let body_end = body_start + close_rel;
        blocks.push(source[body_start..body_end].to_string());
        cursor = body_end + "</script>".len();
    }
    blocks
}

/// Strips `//` line comments and `/* ... */` block comments while preserving string literals.
fn strip_c_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                out.push(c as char);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    out.push(bytes[i] as char);
                    i += 1;
                } else if c == quote {
                    break;
                }
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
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
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        let ch_start = i;
        i += 1;
        while i < bytes.len() && !source.is_char_boundary(i) {
            i += 1;
        }
        out.push_str(&source[ch_start..i]);
    }
    out
}

fn read_quoted(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let quote = s.as_bytes().first().copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let rest = &s[1..];
    let mut escaped = false;
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch as u32 == quote as u32 {
            return Some((&rest[..idx], &rest[idx + 1..]));
        }
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn keyword_boundary_before(s: &str, idx: usize) -> bool {
    idx == 0 || !is_ident_byte(s.as_bytes()[idx - 1])
}

fn extract_js_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    let bytes = clean.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Skip string literals so keywords inside strings are ignored.
        if bytes[i] == b'"' || bytes[i] == b'\'' || bytes[i] == b'`' {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }

        let rest = &clean[i..];

        // `from "spec"` (covers `import ... from`, `import type ... from`, `export ... from`)
        if rest.starts_with("from") && keyword_boundary_before(&clean, i) {
            let after = &rest[4..];
            if after.starts_with(|c: char| c.is_whitespace() || c == '\'' || c == '"') {
                if let Some((spec, _)) = read_quoted(after) {
                    if !spec.is_empty() {
                        out.push(RawImport::new(ImportKind::JsModule, spec));
                    }
                    i += 4;
                    continue;
                }
            }
        }

        // Side-effect `import "spec"` or dynamic `import("spec")`
        if rest.starts_with("import") && keyword_boundary_before(&clean, i) {
            let after = rest[6..].trim_start();
            if let Some((spec, _)) = read_quoted(after) {
                if !spec.is_empty() {
                    out.push(RawImport::new(ImportKind::JsModule, spec));
                }
                i += 6;
                continue;
            }
            if let Some(paren) = after.strip_prefix('(') {
                if let Some((spec, _)) = read_quoted(paren) {
                    if !spec.is_empty() {
                        out.push(RawImport::new(ImportKind::JsModule, spec));
                    }
                }
                i += 6;
                continue;
            }
        }

        // `require("spec")`
        if rest.starts_with("require") && keyword_boundary_before(&clean, i) {
            let after = rest[7..].trim_start();
            if let Some(paren) = after.strip_prefix('(') {
                if let Some((spec, _)) = read_quoted(paren) {
                    if !spec.is_empty() {
                        out.push(RawImport::new(ImportKind::JsModule, spec));
                    }
                }
                i += 7;
                continue;
            }
        }

        i += 1;
        while i < bytes.len() && !clean.is_char_boundary(i) {
            i += 1;
        }
    }

    out
}

fn extract_rust_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();

    // Collect statements separated by `;` (skipping inline `{ ... }` bodies for `mod foo { ... }`).
    let mut stmt = String::new();
    let mut brace_depth = 0usize;
    let mut in_use = false;

    for ch in clean.chars() {
        if ch == ';' && brace_depth == 0 {
            parse_rust_statement(stmt.trim(), &mut out);
            stmt.clear();
            in_use = false;
            continue;
        }
        if ch == '{' {
            if !in_use {
                // Could be `use foo::{...}` or `fn x() {`
                let trimmed = strip_rust_vis_and_attrs(stmt.trim());
                if trimmed.starts_with("use ") {
                    in_use = true;
                    brace_depth += 1;
                    stmt.push(ch);
                } else {
                    // Not a use statement; reset buffer so inner `use`/`mod` statements are parsed cleanly.
                    stmt.clear();
                }
            } else {
                brace_depth += 1;
                stmt.push(ch);
            }
            continue;
        }
        if ch == '}' {
            if in_use && brace_depth > 0 {
                brace_depth -= 1;
                stmt.push(ch);
            } else {
                stmt.clear();
            }
            continue;
        }
        stmt.push(ch);
    }

    out
}

fn strip_rust_vis_and_attrs(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with("#[") {
            if let Some(end) = s.find(']') {
                s = &s[end + 1..];
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix("pub") {
            let next = rest.as_bytes().first().copied();
            if next == Some(b' ') || next == Some(b'\t') || next == Some(b'\n') {
                s = rest.trim_start();
                continue;
            }
            if rest.starts_with('(') {
                if let Some(end) = rest.find(')') {
                    s = &rest[end + 1..];
                    continue;
                }
            }
        }
        break;
    }
    s.trim()
}

fn parse_rust_statement(raw: &str, out: &mut Vec<RawImport>) {
    let s = strip_rust_vis_and_attrs(raw);
    if let Some(rest) = s.strip_prefix("mod ") {
        let name = rest.trim();
        if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            out.push(RawImport::new(ImportKind::RustMod, name));
        }
        return;
    }
    if let Some(rest) = s.strip_prefix("use ") {
        let mut expanded = Vec::new();
        expand_rust_use_tree("", rest.trim(), &mut expanded);
        for path in expanded {
            let trimmed = path.trim().trim_start_matches("::");
            if !trimmed.is_empty() {
                out.push(RawImport::new(ImportKind::RustUse, trimmed));
            }
        }
    }
}

fn expand_rust_use_tree(prefix: &str, expr: &str, out: &mut Vec<String>) {
    let expr = expr.trim();
    if expr.is_empty() {
        return;
    }
    if let Some(open) = expr.find('{') {
        if let Some(close) = expr.rfind('}') {
            let head = expr[..open].trim().trim_end_matches("::");
            let next_prefix = if prefix.is_empty() {
                head.to_string()
            } else if head.is_empty() {
                prefix.to_string()
            } else {
                format!("{prefix}::{head}")
            };
            let inner = &expr[open + 1..close];
            for item in split_top_level_commas(inner) {
                expand_rust_use_tree(&next_prefix, item, out);
            }
            return;
        }
    }
    // Strip `as alias`
    let path = expr.split(" as ").next().unwrap_or(expr).trim();
    if path == "self" {
        if !prefix.is_empty() {
            out.push(prefix.to_string());
        }
        return;
    }
    if path == "*" {
        if !prefix.is_empty() {
            out.push(prefix.to_string());
        }
        return;
    }
    let full = if prefix.is_empty() { path.to_string() } else { format!("{prefix}::{path}") };
    out.push(full);
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(s[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn extract_python_imports(source: &str) -> Vec<RawImport> {
    let mut out = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i].split('#').next().unwrap_or("").trim();
        if let Some(rest) = line.strip_prefix("import ") {
            for part in rest.split(',') {
                let target = part.split_whitespace().next().unwrap_or("");
                if !target.is_empty() {
                    out.push(RawImport::new(ImportKind::Python, target));
                }
            }
        } else if let Some(rest) = line.strip_prefix("from ") {
            // Collect multiline parenthesized imports
            let mut full = rest.to_string();
            if full.contains('(') && !full.contains(')') {
                while i + 1 < lines.len() {
                    i += 1;
                    let next = lines[i].split('#').next().unwrap_or("").trim();
                    full.push(' ');
                    full.push_str(next);
                    if next.contains(')') {
                        break;
                    }
                }
            }
            if let Some((module_part, names_part)) = full.split_once(" import ") {
                let module = module_part.trim();
                let names = names_part.trim().trim_start_matches('(').trim_end_matches(')');
                if !module.is_empty() && !module.chars().all(|c| c == '.') {
                    out.push(RawImport::new(ImportKind::Python, module));
                }
                for item in names.split(',') {
                    let sym = item.split_whitespace().next().unwrap_or("");
                    if sym.is_empty() || sym == "*" {
                        continue;
                    }
                    let combined = if module.ends_with('.') { format!("{module}{sym}") } else { format!("{module}.{sym}") };
                    out.push(RawImport::new(ImportKind::Python, combined));
                }
            }
        }
        i += 1;
    }

    out
}

fn extract_go_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    let mut in_block = false;

    for line in clean.lines() {
        let t = line.trim();
        if in_block {
            if t.starts_with(')') {
                in_block = false;
                continue;
            }
            if let Some(q_idx) = t.find('"') {
                if let Some((spec, _)) = read_quoted(&t[q_idx..]) {
                    if !spec.is_empty() {
                        out.push(RawImport::new(ImportKind::Go, spec));
                    }
                }
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("import") {
            let after = rest.trim_start();
            if after.starts_with('(') {
                if !after.contains(')') {
                    in_block = true;
                } else if let Some(q_idx) = after.find('"') {
                    if let Some((spec, _)) = read_quoted(&after[q_idx..]) {
                        if !spec.is_empty() {
                            out.push(RawImport::new(ImportKind::Go, spec));
                        }
                    }
                }
            } else if let Some(q_idx) = after.find('"') {
                if let Some((spec, _)) = read_quoted(&after[q_idx..]) {
                    if !spec.is_empty() {
                        out.push(RawImport::new(ImportKind::Go, spec));
                    }
                }
            }
        }
    }

    out
}

fn extract_jvm_imports(source: &str, kind: ImportKind) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        if let Some(mut rest) = t.strip_prefix("import ") {
            rest = rest.trim_start();
            if let Some(r) = rest.strip_prefix("static ") {
                rest = r.trim_start();
            }
            let spec = rest.split(" as ").next().unwrap_or(rest).trim_end_matches(';').trim();
            if !spec.is_empty() {
                out.push(RawImport::new(kind, spec));
            }
        }
    }
    out
}

fn extract_csharp_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let mut t = line.trim();
        if let Some(r) = t.strip_prefix("global ") {
            t = r.trim_start();
        }
        if let Some(mut rest) = t.strip_prefix("using ") {
            rest = rest.trim_start();
            if rest.starts_with('(') {
                continue; // `using (var x = ...)` statement
            }
            if let Some(r) = rest.strip_prefix("static ") {
                rest = r.trim_start();
            }
            // Alias `using Foo = Bar.Baz;`
            if let Some((_, rhs)) = rest.split_once('=') {
                rest = rhs.trim();
            }
            let spec = rest.trim_end_matches(';').trim();
            if !spec.is_empty() && !spec.contains(' ') {
                out.push(RawImport::new(ImportKind::CSharp, spec));
            }
        }
    }
    out
}

fn extract_php_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("use ") {
            let rest = rest.trim_end_matches(';').trim();
            if let Some(open) = rest.find('{') {
                if let Some(close) = rest.rfind('}') {
                    let prefix = rest[..open].trim().trim_end_matches('\\');
                    for item in rest[open + 1..close].split(',') {
                        let name = item.trim().split(" as ").next().unwrap_or("").trim();
                        if !name.is_empty() {
                            out.push(RawImport::new(ImportKind::PhpUse, format!("{prefix}\\{name}")));
                        }
                    }
                    continue;
                }
            }
            let spec = rest.split(" as ").next().unwrap_or(rest).trim().trim_start_matches('\\');
            if !spec.is_empty() && !spec.contains(' ') {
                out.push(RawImport::new(ImportKind::PhpUse, spec));
            }
            continue;
        }
        for kw in ["require_once", "require", "include_once", "include"] {
            if let Some(rest) = t.strip_prefix(kw) {
                let first = rest.as_bytes().first().copied();
                if first == Some(b' ') || first == Some(b'(') {
                    if let Some(q_idx) = rest.find(['\'', '"']) {
                        if let Some((spec, _)) = read_quoted(&rest[q_idx..]) {
                            let spec = spec.trim_start_matches('/');
                            if !spec.is_empty() {
                                out.push(RawImport::new(ImportKind::PhpRequire, spec));
                            }
                        }
                    }
                }
                break;
            }
        }
    }
    out
}

fn extract_ruby_imports(source: &str) -> Vec<RawImport> {
    let mut out = Vec::new();
    for line in source.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        if let Some(rest) = t.strip_prefix("require_relative") {
            let after = rest.trim_start().trim_start_matches('(');
            if let Some((spec, _)) = read_quoted(after) {
                if !spec.is_empty() {
                    out.push(RawImport::new(ImportKind::RubyRelative, spec));
                }
            }
        }
    }
    out
}

fn extract_dart_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        for kw in ["import ", "export ", "part "] {
            if let Some(rest) = t.strip_prefix(kw) {
                if let Some((spec, _)) = read_quoted(rest) {
                    if !spec.is_empty() {
                        out.push(RawImport::new(ImportKind::Dart, spec));
                    }
                }
                break;
            }
        }
    }
    out
}

fn extract_c_includes(source: &str) -> Vec<RawImport> {
    let mut out = Vec::new();
    for line in source.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix('#') {
            let rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix("include") {
                let after = after.trim_start();
                if after.starts_with('"') {
                    if let Some((spec, _)) = read_quoted(after) {
                        if !spec.is_empty() {
                            out.push(RawImport::new(ImportKind::CInclude, spec));
                        }
                    }
                }
            }
        }
    }
    out
}

fn extract_swift_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("import ") {
            let name = rest.split_whitespace().last().unwrap_or("").trim();
            if !name.is_empty() {
                out.push(RawImport::new(ImportKind::Swift, name));
            }
        }
    }
    out
}

fn extract_scala_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("import ") {
            if let Some(open) = rest.find('{') {
                if let Some(close) = rest.rfind('}') {
                    let prefix = rest[..open].trim().trim_end_matches('.');
                    for item in rest[open + 1..close].split(',') {
                        let name = item.trim().split("=>").next().unwrap_or("").trim();
                        if !name.is_empty() && name != "_" {
                            out.push(RawImport::new(ImportKind::Scala, format!("{prefix}.{name}")));
                        }
                    }
                    continue;
                }
            }
            let spec = rest.trim();
            if !spec.is_empty() {
                out.push(RawImport::new(ImportKind::Scala, spec));
            }
        }
    }
    out
}

fn extract_elixir_imports(source: &str) -> Vec<RawImport> {
    let mut out = Vec::new();
    for line in source.lines() {
        let t = line.split('#').next().unwrap_or("").trim();
        for kw in ["alias ", "import ", "use "] {
            if let Some(rest) = t.strip_prefix(kw) {
                let spec = rest.split(',').next().unwrap_or("").trim();
                if !spec.is_empty() && spec.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    out.push(RawImport::new(ImportKind::Elixir, spec));
                }
                break;
            }
        }
    }
    out
}

fn extract_lua_imports(source: &str) -> Vec<RawImport> {
    let mut out = Vec::new();
    for line in source.lines() {
        let t = line.split("--").next().unwrap_or("");
        let mut cursor = t;
        while let Some(idx) = cursor.find("require") {
            let after = &cursor[idx + 7..];
            let trimmed = after.trim_start().trim_start_matches('(');
            if let Some((spec, rest)) = read_quoted(trimmed) {
                if !spec.is_empty() {
                    out.push(RawImport::new(ImportKind::Lua, spec));
                }
                cursor = rest;
            } else {
                cursor = after;
            }
        }
    }
    out
}

fn extract_zig_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    let mut cursor = clean.as_str();
    while let Some(idx) = cursor.find("@import") {
        let after = cursor[idx + 7..].trim_start();
        if let Some(paren) = after.strip_prefix('(') {
            if let Some((spec, rest)) = read_quoted(paren) {
                if !spec.is_empty() {
                    out.push(RawImport::new(ImportKind::Zig, spec));
                }
                cursor = rest;
                continue;
            }
        }
        cursor = after;
    }
    out
}

fn extract_solidity_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        if t.starts_with("import ") {
            if let Some(q_idx) = t.find(['"', '\'']) {
                if let Some((spec, _)) = read_quoted(&t[q_idx..]) {
                    if !spec.is_empty() {
                        out.push(RawImport::new(ImportKind::Solidity, spec));
                    }
                }
            }
        }
    }
    out
}

fn extract_proto_imports(source: &str) -> Vec<RawImport> {
    let clean = strip_c_comments(source);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        if let Some(mut rest) = t.strip_prefix("import ") {
            rest = rest.trim_start();
            for modifier in ["public ", "weak "] {
                if let Some(r) = rest.strip_prefix(modifier) {
                    rest = r.trim_start();
                }
            }
            if let Some((spec, _)) = read_quoted(rest) {
                if !spec.is_empty() {
                    out.push(RawImport::new(ImportKind::Proto, spec));
                }
            }
        }
    }
    out
}
