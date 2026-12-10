use crate::Symbol;
use tree_sitter::Node;

pub(super) fn extract_c_declarator_name(node: Node, src: &[u8]) -> String {
    match node.kind() {
        "identifier" | "field_identifier" | "type_identifier" | "qualified_identifier" | "destructor_name" => {
            node.utf8_text(src).unwrap_or("").trim().to_string()
        }
        _ => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                return extract_c_declarator_name(inner, src);
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let name = extract_c_declarator_name(child, src);
                if !name.is_empty() {
                    return name;
                }
            }
            String::new()
        }
    }
}

pub(super) fn push_js_arrow_functions(decl: Node, src: &[u8], parent: Option<&str>, out: &mut Vec<Symbol>) {
    let mut cursor = decl.walk();
    for d in decl.named_children(&mut cursor).filter(|d| d.kind() == "variable_declarator") {
        let is_fn =
            d.child_by_field_name("value").is_some_and(|v| matches!(v.kind(), "arrow_function" | "function_expression" | "function"));
        if !is_fn {
            continue;
        }
        if let Some(name) = d.child_by_field_name("name").and_then(|n| n.utf8_text(src).ok()) {
            out.push(Symbol {
                name: name.to_string(),
                kind: "fn".into(),
                line: d.start_position().row as u32 + 1,
                parent: parent.map(str::to_string),
            });
        }
    }
}

pub(super) fn push_zig_var(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut name = String::new();
    let mut kind = "const";
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if name.is_empty() && child.kind() == "identifier" {
            name = child.utf8_text(src).unwrap_or("").to_string();
        } else if matches!(child.kind(), "struct_declaration" | "container_declaration") {
            let txt = child.utf8_text(src).unwrap_or("");
            if txt.starts_with("struct") {
                kind = "struct";
            } else if txt.starts_with("enum") {
                kind = "enum";
            } else if txt.starts_with("union") {
                kind = "type";
            }
        }
    }
    if !name.is_empty() {
        out.push(Symbol { name, kind: kind.into(), line: node.start_position().row as u32 + 1, parent: None });
    }
}

pub(super) fn walk_elixir(node: Node, src: &[u8], parent: Option<&str>, depth: u8, out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "call" {
            let target = child.child_by_field_name("target").and_then(|n| n.utf8_text(src).ok()).unwrap_or("");
            let (sym_kind, descend) = match target {
                "defmodule" | "defprotocol" => ("mod", true),
                "def" | "defp" => (if parent.is_some() && depth > 0 { "method" } else { "fn" }, false),
                "defmacro" | "defmacrop" => ("macro", false),
                "defstruct" => ("struct", false),
                _ => continue,
            };
            let args = child.named_children(&mut child.walk()).find(|c| c.kind() == "arguments");
            let name = args
                .and_then(|a| a.named_child(0))
                .map(|first| {
                    if first.kind() == "call" {
                        first.child_by_field_name("target").and_then(|n| n.utf8_text(src).ok()).unwrap_or("").to_string()
                    } else {
                        first.utf8_text(src).unwrap_or("").trim().to_string()
                    }
                })
                .unwrap_or_default();
            if !name.is_empty() {
                out.push(Symbol {
                    name: name.clone(),
                    kind: sym_kind.into(),
                    line: child.start_position().row as u32 + 1,
                    parent: parent.map(str::to_string),
                });
                if descend && depth == 0 {
                    if let Some(do_block) = child.named_children(&mut child.walk()).find(|c| c.kind() == "do_block") {
                        walk_elixir(do_block, src, Some(&name), depth + 1, out);
                    }
                }
            }
        }
    }
}

pub(super) fn walk_r(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "binary_operator" {
            let op = child.child_by_field_name("operator").and_then(|n| n.utf8_text(src).ok()).unwrap_or("");
            if !matches!(op, "<-" | "=" | "<<-") {
                continue;
            }
            let lhs = child.child_by_field_name("lhs").and_then(|n| n.utf8_text(src).ok()).unwrap_or("").trim();
            let rhs_is_fn = child.child_by_field_name("rhs").is_some_and(|n| n.kind() == "function_definition");
            if rhs_is_fn && !lhs.is_empty() {
                out.push(Symbol { name: lhs.to_string(), kind: "fn".into(), line: child.start_position().row as u32 + 1, parent: None });
            }
        }
    }
}

pub(super) fn walk_markdown(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "atx_heading" {
            let raw = cur.utf8_text(src).unwrap_or("").trim();
            let title = raw.trim_start_matches('#').trim();
            if !title.is_empty() {
                out.push(Symbol {
                    name: title.chars().take(80).collect(),
                    kind: "heading".into(),
                    line: cur.start_position().row as u32 + 1,
                    parent: None,
                });
            }
            continue;
        }
        for i in (0..cur.named_child_count()).rev() {
            if let Some(ch) = cur.named_child(i) {
                stack.push(ch);
            }
        }
    }
}

pub(super) fn walk_html(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "element" {
            let mut cursor = cur.walk();
            for child in cur.named_children(&mut cursor) {
                if child.kind() == "start_tag" {
                    let mut ac = child.walk();
                    for attr in child.named_children(&mut ac).filter(|a| a.kind() == "attribute") {
                        let attr_name = attr.named_child(0).and_then(|n| n.utf8_text(src).ok()).unwrap_or("");
                        if attr_name.eq_ignore_ascii_case("id") {
                            let val = attr
                                .named_child(1)
                                .and_then(|n| n.utf8_text(src).ok())
                                .unwrap_or("")
                                .trim_matches(|c| c == '"' || c == '\'');
                            if !val.is_empty() {
                                out.push(Symbol {
                                    name: format!("#{val}"),
                                    kind: "element".into(),
                                    line: cur.start_position().row as u32 + 1,
                                    parent: None,
                                });
                            }
                        }
                    }
                }
            }
        }
        for i in (0..cur.named_child_count()).rev() {
            if let Some(ch) = cur.named_child(i) {
                stack.push(ch);
            }
        }
    }
}

pub(super) fn walk_css(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "rule_set" {
            if let Some(sel) = child.named_child(0).and_then(|n| n.utf8_text(src).ok()) {
                let clean: String = sel.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(64).collect();
                if !clean.is_empty() {
                    out.push(Symbol { name: clean, kind: "rule".into(), line: child.start_position().row as u32 + 1, parent: None });
                }
            }
        } else if child.kind() == "keyframes_statement" {
            let name = child
                .named_children(&mut child.walk())
                .find(|c| c.kind() == "keyframes_name")
                .and_then(|n| n.utf8_text(src).ok())
                .unwrap_or("");
            if !name.is_empty() {
                out.push(Symbol {
                    name: name.to_string(),
                    kind: "keyframes".into(),
                    line: child.start_position().row as u32 + 1,
                    parent: None,
                });
            }
        }
    }
}

pub(super) fn walk_json(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let Some(obj) = node.named_child(0).filter(|n| n.kind() == "object") else { return };
    let mut cursor = obj.walk();
    for pair in obj.named_children(&mut cursor).filter(|c| c.kind() == "pair") {
        if let Some(key) = pair.child_by_field_name("key").and_then(|n| n.utf8_text(src).ok()) {
            let clean = key.trim_matches('"');
            if !clean.is_empty() {
                out.push(Symbol { name: clean.to_string(), kind: "key".into(), line: pair.start_position().row as u32 + 1, parent: None });
            }
        }
    }
}

pub(super) fn walk_yaml(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    // Top-level mapping keys in the first document
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "block_mapping" {
            let mut cursor = cur.walk();
            for pair in cur.named_children(&mut cursor).filter(|c| c.kind() == "block_mapping_pair") {
                if let Some(key) = pair.child_by_field_name("key").and_then(|n| n.utf8_text(src).ok()) {
                    let clean = key.trim().trim_matches(|c| c == '"' || c == '\'');
                    if !clean.is_empty() {
                        out.push(Symbol {
                            name: clean.to_string(),
                            kind: "key".into(),
                            line: pair.start_position().row as u32 + 1,
                            parent: None,
                        });
                    }
                }
            }
            return;
        }
        for i in (0..cur.named_child_count()).rev() {
            if let Some(ch) = cur.named_child(i) {
                stack.push(ch);
            }
        }
    }
}

pub(super) fn walk_toml(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "table" | "table_array_element" => {
                if let Some(header) = child.named_child(0).and_then(|n| n.utf8_text(src).ok()) {
                    let clean = header.trim();
                    if !clean.is_empty() {
                        out.push(Symbol {
                            name: clean.to_string(),
                            kind: "section".into(),
                            line: child.start_position().row as u32 + 1,
                            parent: None,
                        });
                    }
                }
            }
            "pair" => {
                if let Some(key) = child.named_child(0).and_then(|n| n.utf8_text(src).ok()) {
                    let clean = key.trim().trim_matches('"');
                    if !clean.is_empty() {
                        out.push(Symbol {
                            name: clean.to_string(),
                            kind: "key".into(),
                            line: child.start_position().row as u32 + 1,
                            parent: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn walk_hcl(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "block" {
            let mut parts = Vec::new();
            let mut cursor = cur.walk();
            for ch in cur.named_children(&mut cursor) {
                if matches!(ch.kind(), "identifier" | "string_lit") {
                    let t = ch.utf8_text(src).unwrap_or("").trim().trim_matches('"').to_string();
                    if !t.is_empty() {
                        parts.push(t);
                    }
                }
            }
            if !parts.is_empty() {
                let kind = parts[0].clone();
                let name = if parts.len() > 1 { parts[1..].join(".") } else { kind.clone() };
                out.push(Symbol { name, kind, line: cur.start_position().row as u32 + 1, parent: None });
            }
            continue;
        }
        for i in (0..cur.named_child_count()).rev() {
            if let Some(ch) = cur.named_child(i) {
                stack.push(ch);
            }
        }
    }
}
