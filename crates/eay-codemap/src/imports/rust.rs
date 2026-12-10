use super::*;

pub(super) fn extract_rust_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn strip_rust_vis_and_attrs(mut s: &str) -> &str {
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

pub(super) fn parse_rust_statement(raw: &str, out: &mut Vec<RawImport>) {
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

pub(super) fn expand_rust_use_tree(prefix: &str, expr: &str, out: &mut Vec<String>) {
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

pub(super) fn split_top_level_commas(s: &str) -> Vec<&str> {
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
