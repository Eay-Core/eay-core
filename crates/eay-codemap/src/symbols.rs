//! Multi-language top-level symbol extraction using tree-sitter + Vue `<script>` delegation
//! + line patterns for SQL, OCaml and Julia.

use crate::grammars::grammar;
use crate::patterns::extract_pattern_symbols;
use crate::{Lang, Symbol};
use tree_sitter::{Node, Parser};

pub(crate) fn extract_symbols_inner(lang: Lang, source: &str) -> Vec<Symbol> {
    if matches!(lang, Lang::Sql | Lang::OCaml | Lang::Julia) {
        return extract_pattern_symbols(lang, source);
    }
    if lang == Lang::Vue {
        return extract_vue_symbols(source);
    }
    if lang == Lang::Svelte {
        return extract_svelte_symbols(source);
    }
    let Some(language) = grammar(lang) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(lang, tree.root_node(), source.as_bytes(), None, 0, &mut out);
    out
}

/// Extracts `<script>` / `<script lang="ts">` blocks from Vue SFCs and parses them as TS or JS,
/// shifting line numbers so they match the original `.vue` file.
pub(crate) fn extract_vue_scripts(source: &str) -> Vec<(Lang, usize, &str)> {
    let mut blocks = Vec::new();
    let lower = source.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(rel_start) = lower[offset..].find("<script") {
        let tag_start = offset + rel_start;
        let Some(rel_gt) = lower[tag_start..].find('>') else { break };
        let open_end = tag_start + rel_gt + 1;
        let open_tag = &lower[tag_start..open_end];
        let Some(rel_close) = lower[open_end..].find("</script") else { break };
        let body_end = open_end + rel_close;
        let line_offset = source[..open_end].bytes().filter(|&b| b == b'\n').count();
        let script_lang = if open_tag.contains("lang=\"ts\"")
            || open_tag.contains("lang='ts'")
            || open_tag.contains("lang=\"tsx\"")
            || open_tag.contains("lang='tsx'")
        {
            Lang::TypeScript
        } else {
            Lang::JavaScript
        };
        blocks.push((script_lang, line_offset, &source[open_end..body_end]));
        offset = body_end + 8;
    }
    blocks
}

fn extract_vue_symbols(source: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (script_lang, line_offset, body) in extract_vue_scripts(source) {
        for mut sym in extract_symbols_inner(script_lang, body) {
            sym.line += line_offset as u32;
            out.push(sym);
        }
    }
    out
}

fn extract_svelte_symbols(source: &str) -> Vec<Symbol> {
    // Parse with tree-sitter-svelte-ng for script_element blocks, then extract TS/JS symbols from each script.
    let mut out = Vec::new();
    if let Some(language) = grammar(Lang::Svelte) {
        let mut parser = Parser::new();
        if parser.set_language(&language).is_ok() {
            if let Some(tree) = parser.parse(source, None) {
                let mut cursor = tree.root_node().walk();
                for child in tree.root_node().named_children(&mut cursor) {
                    if child.kind() == "script_element" {
                        let start_tag_text = child
                            .named_children(&mut child.walk())
                            .find(|c| c.kind() == "start_tag")
                            .and_then(|c| c.utf8_text(source.as_bytes()).ok())
                            .unwrap_or("");
                        let is_ts = start_tag_text.contains("ts") || start_tag_text.contains("typescript");
                        let script_lang = if is_ts { Lang::TypeScript } else { Lang::JavaScript };
                        if let Some(raw) = child.named_children(&mut child.walk()).find(|c| c.kind() == "raw_text") {
                            let line_offset = raw.start_position().row;
                            if let Ok(body) = raw.utf8_text(source.as_bytes()) {
                                for mut sym in extract_symbols_inner(script_lang, body) {
                                    sym.line += line_offset as u32;
                                    out.push(sym);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if out.is_empty() {
        return extract_vue_symbols(source);
    }
    out
}

/// Maps a declaration node to `(symbol_kind, should_descend_into_body)`.
fn classify(lang: Lang, kind: &str) -> Option<(&'static str, bool)> {
    Some(match (lang, kind) {
        // Rust
        (Lang::Rust, "function_item" | "function_signature_item") => ("fn", false),
        (Lang::Rust, "struct_item") => ("struct", false),
        (Lang::Rust, "enum_item") => ("enum", false),
        (Lang::Rust, "trait_item") => ("trait", true),
        (Lang::Rust, "impl_item") => ("impl", true),
        (Lang::Rust, "mod_item") => ("mod", true),
        (Lang::Rust, "type_item") => ("type", false),
        (Lang::Rust, "const_item" | "static_item") => ("const", false),
        (Lang::Rust, "macro_definition") => ("macro", false),

        // Python
        (Lang::Python, "function_definition") => ("fn", false),
        (Lang::Python, "class_definition") => ("class", true),

        // JS / TS / TSX
        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "function_declaration" | "generator_function_declaration") => ("fn", false),
        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "class_declaration" | "abstract_class_declaration") => ("class", true),
        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "method_definition" | "method_signature" | "abstract_method_signature") => {
            ("method", false)
        }
        (Lang::TypeScript | Lang::Tsx, "interface_declaration") => ("interface", false),
        (Lang::TypeScript | Lang::Tsx, "type_alias_declaration") => ("type", false),
        (Lang::TypeScript | Lang::Tsx, "enum_declaration") => ("enum", false),
        (Lang::TypeScript | Lang::Tsx, "internal_module" | "module") => ("mod", true),

        // Go
        (Lang::Go, "function_declaration") => ("fn", false),
        (Lang::Go, "method_declaration") => ("method", false),
        (Lang::Go, "type_spec") => ("type", false),
        (Lang::Go, "const_spec") => ("const", false),

        // Java
        (Lang::Java, "class_declaration") => ("class", true),
        (Lang::Java, "interface_declaration") => ("interface", true),
        (Lang::Java, "enum_declaration") => ("enum", true),
        (Lang::Java, "record_declaration") => ("struct", true),
        (Lang::Java, "method_declaration" | "constructor_declaration") => ("method", false),

        // Kotlin
        (Lang::Kotlin, "class_declaration") => ("class", true),
        (Lang::Kotlin, "object_declaration") => ("class", true),
        (Lang::Kotlin, "function_declaration") => ("fn", false),
        (Lang::Kotlin, "type_alias") => ("type", false),

        // C / C++
        (Lang::C | Lang::Cpp, "function_definition") => ("fn", false),
        (Lang::C | Lang::Cpp, "struct_specifier") => ("struct", true),
        (Lang::C | Lang::Cpp, "enum_specifier") => ("enum", false),
        (Lang::C | Lang::Cpp, "type_definition") => ("type", false),
        (Lang::C | Lang::Cpp, "preproc_function_def" | "preproc_def") => ("macro", false),
        (Lang::Cpp, "class_specifier") => ("class", true),
        (Lang::Cpp, "namespace_definition") => ("mod", true),

        // C#
        (Lang::CSharp, "class_declaration") => ("class", true),
        (Lang::CSharp, "struct_declaration" | "record_declaration") => ("struct", true),
        (Lang::CSharp, "interface_declaration") => ("interface", true),
        (Lang::CSharp, "enum_declaration") => ("enum", false),
        (Lang::CSharp, "namespace_declaration" | "file_scoped_namespace_declaration") => ("mod", true),
        (Lang::CSharp, "method_declaration" | "constructor_declaration") => ("method", false),

        // PHP
        (Lang::Php, "function_definition") => ("fn", false),
        (Lang::Php, "class_declaration") => ("class", true),
        (Lang::Php, "interface_declaration") => ("interface", true),
        (Lang::Php, "trait_declaration") => ("trait", true),
        (Lang::Php, "enum_declaration") => ("enum", true),
        (Lang::Php, "method_declaration") => ("method", false),
        (Lang::Php, "namespace_definition") => ("mod", true),

        // Ruby
        (Lang::Ruby, "method" | "singleton_method") => ("fn", false),
        (Lang::Ruby, "class") => ("class", true),
        (Lang::Ruby, "module") => ("mod", true),

        // Swift
        (Lang::Swift, "function_declaration") => ("fn", false),
        (Lang::Swift, "class_declaration") => ("class", true),
        (Lang::Swift, "protocol_declaration") => ("interface", true),
        (Lang::Swift, "typealias_declaration") => ("type", false),

        // Dart
        (Lang::Dart, "class_declaration" | "class_definition" | "mixin_declaration" | "extension_declaration") => ("class", true),
        (Lang::Dart, "enum_declaration") => ("enum", false),
        (Lang::Dart, "function_declaration" | "function_signature") => ("fn", false),
        (Lang::Dart, "method_declaration" | "method_signature") => ("method", false),
        (Lang::Dart, "type_alias") => ("type", false),

        // Scala
        (Lang::Scala, "class_definition" | "object_definition") => ("class", true),
        (Lang::Scala, "trait_definition") => ("trait", true),
        (Lang::Scala, "enum_definition") => ("enum", true),
        (Lang::Scala, "function_definition" | "function_declaration") => ("fn", false),
        (Lang::Scala, "type_definition") => ("type", false),

        // Lua
        (Lang::Lua, "function_declaration") => ("fn", false),

        // Bash
        (Lang::Bash, "function_definition") => ("fn", false),

        // Zig
        (Lang::Zig, "function_declaration") => ("fn", false),
        (Lang::Zig, "test_declaration") => ("test", false),

        // Haskell
        (Lang::Haskell, "function" | "signature") => ("fn", false),
        (Lang::Haskell, "data_type" | "newtype" | "type_synomym" | "type_alias") => ("type", false),
        (Lang::Haskell, "class") => ("trait", false),

        // Solidity
        (Lang::Solidity, "contract_declaration") => ("class", true),
        (Lang::Solidity, "interface_declaration") => ("interface", true),
        (Lang::Solidity, "library_declaration") => ("mod", true),
        (Lang::Solidity, "struct_declaration") => ("struct", false),
        (Lang::Solidity, "enum_declaration") => ("enum", false),
        (Lang::Solidity, "function_definition") => ("fn", false),
        (Lang::Solidity, "event_definition") => ("event", false),

        // Proto
        (Lang::Proto, "message") => ("struct", true),
        (Lang::Proto, "enum") => ("enum", false),
        (Lang::Proto, "service") => ("interface", true),
        (Lang::Proto, "rpc") => ("method", false),

        _ => return None,
    })
}

fn walk(lang: Lang, node: Node, src: &[u8], parent: Option<&str>, depth: u8, out: &mut Vec<Symbol>) {
    // Dedicated handlers for structured / data / DSL grammars
    match lang {
        Lang::Markdown => {
            walk_markdown(node, src, out);
            return;
        }
        Lang::Html => {
            walk_html(node, src, out);
            return;
        }
        Lang::Css => {
            walk_css(node, src, out);
            return;
        }
        Lang::Json => {
            walk_json(node, src, out);
            return;
        }
        Lang::Yaml => {
            walk_yaml(node, src, out);
            return;
        }
        Lang::Toml => {
            walk_toml(node, src, out);
            return;
        }
        Lang::Hcl => {
            walk_hcl(node, src, out);
            return;
        }
        Lang::Elixir => {
            walk_elixir(node, src, parent, depth, out);
            return;
        }
        Lang::R => {
            walk_r(node, src, out);
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let kind = child.kind();

        // Transparent wrapper nodes whose real declaration sits inside.
        if matches!(
            kind,
            "export_statement"
                | "decorated_definition"
                | "ambient_declaration"
                | "type_declaration"
                | "const_declaration"
                | "declaration"
                | "template_declaration"
                | "linkage_specification"
                | "program"
                | "source_file"
                | "compilation_unit"
                | "translation_unit"
                | "php_tag"
                | "lambda_expression"
                | "class_member"
                | "member_declaration"
                | "declaration_list"
                | "field_declaration_list"
                | "class_body"
                | "interface_body"
                | "enum_body"
                | "contract_body"
                | "message_body"
                | "template_body"
                | "body_statement"
                | "namespace_body"
                | "statement_block"
                | "block"
                | "compound_statement"
                | "declarations"
        ) {
            if depth <= 1 {
                walk(lang, child, src, parent, depth, out);
            }
            continue;
        }

        // JS/TS `const foo = () => {}` at module level.
        if matches!(lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
            && matches!(kind, "lexical_declaration" | "variable_declaration")
            && depth == 0
        {
            push_js_arrow_functions(child, src, parent, out);
            continue;
        }

        // Zig `pub const Foo = struct { ... };` at module level.
        if lang == Lang::Zig && kind == "variable_declaration" && depth == 0 {
            push_zig_var(child, src, out);
            continue;
        }

        // Go `var` or `type_declaration` handled via transparent wrapper above -> `type_spec`, `const_spec`.
        let Some((sym_kind, descend)) = classify(lang, kind) else {
            continue;
        };

        let name = symbol_name(lang, child, src);
        if name.is_empty() {
            continue;
        }
        // Haskell emits both a `signature` and a `function` for the same binding; deduplicate adjacent same-name entries.
        if lang == Lang::Haskell && out.last().is_some_and(|prev| prev.name == name && prev.kind == "fn") {
            continue;
        }

        let sym_kind = if sym_kind == "fn" && parent.is_some() && depth > 0 { "method" } else { sym_kind };
        out.push(Symbol {
            name: name.clone(),
            kind: sym_kind.to_string(),
            line: child.start_position().row as u32 + 1,
            parent: parent.map(str::to_string),
        });
        if descend && depth == 0 {
            walk(lang, child, src, Some(&name), depth + 1, out);
        }
    }
}

fn symbol_name(lang: Lang, node: Node, src: &[u8]) -> String {
    let text = |n: Node| n.utf8_text(src).unwrap_or("").trim().to_string();

    if lang == Lang::Rust && node.kind() == "impl_item" {
        let ty = node.child_by_field_name("type").map(text).unwrap_or_default();
        return match node.child_by_field_name("trait").map(text) {
            Some(tr) if !tr.is_empty() => format!("{tr} for {ty}"),
            _ => ty,
        };
    }
    if lang == Lang::C || lang == Lang::Cpp {
        if node.kind() == "function_definition" {
            if let Some(decl) = node.child_by_field_name("declarator") {
                return extract_c_declarator_name(decl, src);
            }
        }
        if node.kind() == "type_definition" {
            if let Some(decl) = node.child_by_field_name("declarator") {
                return extract_c_declarator_name(decl, src);
            }
        }
    }
    if lang == Lang::Kotlin && matches!(node.kind(), "class_declaration" | "object_declaration" | "function_declaration" | "type_alias") {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if matches!(child.kind(), "type_identifier" | "simple_identifier" | "identifier") {
                return text(child);
            }
        }
    }
    if lang == Lang::Swift
        && matches!(node.kind(), "class_declaration" | "protocol_declaration" | "function_declaration" | "typealias_declaration")
    {
        if let Some(n) = node.child_by_field_name("name") {
            return text(n);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if matches!(child.kind(), "type_identifier" | "simple_identifier") {
                return text(child);
            }
        }
    }
    if lang == Lang::Dart {
        if let Some(n) = node.child_by_field_name("name") {
            return text(n);
        }
        if let Some(sig) = node.child_by_field_name("signature") {
            return symbol_name(lang, sig, src);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "identifier" {
                return text(child);
            }
            if matches!(child.kind(), "function_signature" | "method_signature") {
                return symbol_name(lang, child, src);
            }
        }
    }
    if lang == Lang::Proto {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if matches!(child.kind(), "message_name" | "enum_name" | "service_name" | "rpc_name" | "identifier") {
                return text(child);
            }
        }
    }
    if lang == Lang::Zig && node.kind() == "test_declaration" {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "string" {
                return text(child).trim_matches('"').to_string();
            }
        }
        return "test".to_string();
    }

    if let Some(n) = node.child_by_field_name("name") {
        let s = text(n);
        if !s.is_empty() {
            return s;
        }
    }
    // Fallback: first identifier-like named child
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(child.kind(), "identifier" | "type_identifier" | "constant" | "simple_identifier" | "name" | "word" | "variable") {
            let s = text(child);
            if !s.is_empty() {
                return s;
            }
        }
    }
    String::new()
}

fn extract_c_declarator_name(node: Node, src: &[u8]) -> String {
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

fn push_js_arrow_functions(decl: Node, src: &[u8], parent: Option<&str>, out: &mut Vec<Symbol>) {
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

fn push_zig_var(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_elixir(node: Node, src: &[u8], parent: Option<&str>, depth: u8, out: &mut Vec<Symbol>) {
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

fn walk_r(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_markdown(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_html(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_css(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_json(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_yaml(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_toml(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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

fn walk_hcl(node: Node, src: &[u8], out: &mut Vec<Symbol>) {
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
