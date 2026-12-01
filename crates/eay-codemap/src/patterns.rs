//! Line-pattern symbol extractors for SQL, OCaml and Julia (whose tree-sitter grammars add ~31 MB).

use crate::{Lang, Symbol};

pub(crate) fn extract_pattern_symbols(lang: Lang, source: &str) -> Vec<Symbol> {
    match lang {
        Lang::Sql => extract_sql(source),
        Lang::OCaml => extract_ocaml(source),
        Lang::Julia => extract_julia(source),
        _ => Vec::new(),
    }
}

fn push(out: &mut Vec<Symbol>, kind: &str, name: &str, line: usize, parent: Option<&str>) {
    let clean = name.trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '[' | ']' | ';'));
    if clean.is_empty() {
        return;
    }
    out.push(Symbol { name: clean.to_string(), kind: kind.to_string(), line: line as u32, parent: parent.map(str::to_string) });
}

fn first_ident(rest: &str) -> &str {
    let trimmed = rest.trim_start();
    let end =
        trimmed.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '`' | '"' | '\'' | '!'))).unwrap_or(trimmed.len());
    &trimmed[..end]
}

fn extract_sql(source: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, raw) in source.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("--") || line.starts_with("/*") {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 || !tokens[0].eq_ignore_ascii_case("create") {
            continue;
        }
        let mut i = 1;
        // Skip optional OR REPLACE / TEMP / TEMPORARY / MATERIALIZED / UNIQUE
        while i < tokens.len() {
            let t = tokens[i];
            if t.eq_ignore_ascii_case("or") && tokens.get(i + 1).is_some_and(|n| n.eq_ignore_ascii_case("replace")) {
                i += 2;
            } else if t.eq_ignore_ascii_case("temp")
                || t.eq_ignore_ascii_case("temporary")
                || t.eq_ignore_ascii_case("materialized")
                || t.eq_ignore_ascii_case("unique")
            {
                i += 1;
            } else {
                break;
            }
        }
        let Some(&obj_kind) = tokens.get(i) else { continue };
        let kind = if obj_kind.eq_ignore_ascii_case("table") {
            "table"
        } else if obj_kind.eq_ignore_ascii_case("view") {
            "view"
        } else if obj_kind.eq_ignore_ascii_case("function") {
            "fn"
        } else if obj_kind.eq_ignore_ascii_case("procedure") {
            "proc"
        } else if obj_kind.eq_ignore_ascii_case("index") {
            "index"
        } else if obj_kind.eq_ignore_ascii_case("trigger") {
            "trigger"
        } else if obj_kind.eq_ignore_ascii_case("type") {
            "type"
        } else {
            continue;
        };
        i += 1;
        // Skip optional IF NOT EXISTS / CONCURRENTLY
        if tokens.get(i).is_some_and(|t| t.eq_ignore_ascii_case("concurrently")) {
            i += 1;
        }
        if tokens.get(i).is_some_and(|t| t.eq_ignore_ascii_case("if"))
            && tokens.get(i + 1).is_some_and(|t| t.eq_ignore_ascii_case("not"))
            && tokens.get(i + 2).is_some_and(|t| t.eq_ignore_ascii_case("exists"))
        {
            i += 3;
        }
        if let Some(&name_tok) = tokens.get(i) {
            let name = first_ident(name_tok);
            push(&mut out, kind, name, idx + 1, None);
        }
    }
    out
}

fn extract_ocaml(source: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, raw) in source.lines().enumerate() {
        // Top-level declarations start at column 0 in idiomatic OCaml
        if raw.starts_with(' ') || raw.starts_with('\t') {
            continue;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with("(*") {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 2 {
            continue;
        }
        match tokens[0] {
            "let" => {
                let name_idx = if tokens.get(1) == Some(&"rec") { 2 } else { 1 };
                if let Some(&tok) = tokens.get(name_idx) {
                    let name = first_ident(tok);
                    if !name.is_empty() && name != "_" {
                        push(&mut out, "fn", name, idx + 1, None);
                    }
                }
            }
            "val" => {
                if let Some(&tok) = tokens.get(1) {
                    push(&mut out, "fn", first_ident(tok), idx + 1, None);
                }
            }
            "type" => {
                let mut i = 1;
                if tokens.get(i) == Some(&"nonrec") {
                    i += 1;
                }
                while tokens.get(i).is_some_and(|t| t.starts_with('\'') || t.starts_with('(')) {
                    i += 1;
                }
                if let Some(&tok) = tokens.get(i) {
                    push(&mut out, "type", first_ident(tok), idx + 1, None);
                }
            }
            "module" => {
                let name_idx = if tokens.get(1) == Some(&"type") || tokens.get(1) == Some(&"rec") { 2 } else { 1 };
                if let Some(&tok) = tokens.get(name_idx) {
                    push(&mut out, "mod", first_ident(tok), idx + 1, None);
                }
            }
            "exception" => {
                if let Some(&tok) = tokens.get(1) {
                    push(&mut out, "type", first_ident(tok), idx + 1, None);
                }
            }
            "class" => {
                let name_idx = if tokens.get(1) == Some(&"type") || tokens.get(1) == Some(&"virtual") { 2 } else { 1 };
                if let Some(&tok) = tokens.get(name_idx) {
                    push(&mut out, "class", first_ident(tok), idx + 1, None);
                }
            }
            _ => {}
        }
    }
    out
}

fn extract_julia(source: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, raw) in source.lines().enumerate() {
        let indent = raw.len() - raw.trim_start().len();
        if indent > 4 {
            continue;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 2 {
            continue;
        }
        match tokens[0] {
            "module" | "baremodule" => push(&mut out, "mod", first_ident(tokens[1]), idx + 1, None),
            "function" => push(&mut out, "fn", first_ident(tokens[1]), idx + 1, None),
            "macro" => push(&mut out, "macro", first_ident(tokens[1]), idx + 1, None),
            "struct" => push(&mut out, "struct", first_ident(tokens[1]), idx + 1, None),
            "mutable" if tokens.get(1) == Some(&"struct") => {
                if let Some(&tok) = tokens.get(2) {
                    push(&mut out, "struct", first_ident(tok), idx + 1, None);
                }
            }
            "abstract" if tokens.get(1) == Some(&"type") => {
                if let Some(&tok) = tokens.get(2) {
                    push(&mut out, "type", first_ident(tok), idx + 1, None);
                }
            }
            "const" => push(&mut out, "const", first_ident(tokens[1]), idx + 1, None),
            _ => {}
        }
    }
    out
}
