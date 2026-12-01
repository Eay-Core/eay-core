//! Top-level symbol extraction with tree-sitter (Rust, TypeScript/TSX, JavaScript, Python).
//! Walks declarations at module level plus one level into `impl` / `class` / `mod` / `namespace`
//! bodies, so the Map lists what a reader looks for first without indexing every local.

use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
}

impl Lang {
    pub fn name(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::TypeScript | Lang::Tsx => "typescript",
            Lang::JavaScript => "javascript",
            Lang::Python => "python",
        }
    }

    fn grammar(self) -> tree_sitter::Language {
        match self {
            Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
            Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
        }
    }
}

pub fn language_for(path: &str) -> Option<Lang> {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(match ext.as_str() {
        "rs" => Lang::Rust,
        "ts" | "mts" | "cts" => Lang::TypeScript,
        "tsx" => Lang::Tsx,
        "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
        "py" | "pyi" => Lang::Python,
        _ => return None,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// fn, struct, enum, trait, impl, mod, type, const, class, interface, method.
    pub kind: String,
    /// 1-based line of the declaration.
    pub line: u32,
    /// Enclosing impl/class/module name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

pub fn extract_symbols(lang: Lang, source: &str) -> Vec<Symbol> {
    let mut parser = Parser::new();
    if parser.set_language(&lang.grammar()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else { return Vec::new() };
    let mut out = Vec::new();
    walk(lang, tree.root_node(), source.as_bytes(), None, 0, &mut out);
    out
}

/// Maps a declaration node to (kind, whether to descend into its body for members).
fn classify(lang: Lang, kind: &str) -> Option<(&'static str, bool)> {
    Some(match (lang, kind) {
        (Lang::Rust, "function_item" | "function_signature_item") => ("fn", false),
        (Lang::Rust, "struct_item") => ("struct", false),
        (Lang::Rust, "enum_item") => ("enum", false),
        (Lang::Rust, "trait_item") => ("trait", true),
        (Lang::Rust, "impl_item") => ("impl", true),
        (Lang::Rust, "mod_item") => ("mod", true),
        (Lang::Rust, "type_item") => ("type", false),
        (Lang::Rust, "const_item" | "static_item") => ("const", false),
        (Lang::Rust, "macro_definition") => ("macro", false),
        (Lang::Python, "function_definition") => ("fn", false),
        (Lang::Python, "class_definition") => ("class", true),
        (_, "function_declaration" | "generator_function_declaration") => ("fn", false),
        (_, "class_declaration" | "abstract_class_declaration") => ("class", true),
        (_, "method_definition" | "method_signature" | "abstract_method_signature") => ("method", false),
        (Lang::TypeScript | Lang::Tsx, "interface_declaration") => ("interface", false),
        (Lang::TypeScript | Lang::Tsx, "type_alias_declaration") => ("type", false),
        (Lang::TypeScript | Lang::Tsx, "enum_declaration") => ("enum", false),
        (Lang::TypeScript | Lang::Tsx, "internal_module" | "module") => ("mod", true),
        _ => return None,
    })
}

fn walk(lang: Lang, node: Node, src: &[u8], parent: Option<&str>, depth: u8, out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let kind = child.kind();
        // `export …`, Python decorators: the declaration sits one level down.
        if matches!(kind, "export_statement" | "decorated_definition" | "ambient_declaration") {
            walk(lang, child, src, parent, depth, out);
            continue;
        }
        // `const foo = () => {}` / `const Foo = function …` at module level.
        if matches!(kind, "lexical_declaration" | "variable_declaration") && depth == 0 {
            push_arrow_functions(child, src, parent, out);
            continue;
        }
        let Some((sym_kind, descend)) = classify(lang, kind) else {
            // Bodies of impl/class/mod/trait: `declaration_list`, `class_body`, `block`, …
            if depth > 0 && matches!(kind, "declaration_list" | "class_body" | "block" | "statement_block") {
                walk(lang, child, src, parent, depth, out);
            }
            continue;
        };
        let name = symbol_name(lang, child, src);
        if name.is_empty() {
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
    let text = |n: Node| n.utf8_text(src).unwrap_or("").to_string();
    if lang == Lang::Rust && node.kind() == "impl_item" {
        // `impl Trait for Type` → "Trait for Type"; `impl Type` → "Type".
        let ty = node.child_by_field_name("type").map(text).unwrap_or_default();
        return match node.child_by_field_name("trait").map(text) {
            Some(tr) => format!("{tr} for {ty}"),
            None => ty,
        };
    }
    node.child_by_field_name("name").map(text).unwrap_or_default()
}

fn push_arrow_functions(decl: Node, src: &[u8], parent: Option<&str>, out: &mut Vec<Symbol>) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn names(lang: Lang, src: &str) -> Vec<String> {
        extract_symbols(lang, src)
            .into_iter()
            .map(|s| match s.parent {
                Some(p) => format!("{}:{p}::{}", s.kind, s.name),
                None => format!("{}:{}", s.kind, s.name),
            })
            .collect()
    }

    #[test]
    fn rust_items_and_impl_methods() {
        let src = "pub struct Engine;\nenum Mode { A }\ntrait Run { fn go(&self); }\nimpl Engine {\n    pub fn start(&self) {}\n}\nimpl Run for Engine { fn go(&self) {} }\nmod inner { pub fn helper() {} }\nconst MAX: u32 = 1;\nfn main() { fn local() {} }\n";
        assert_eq!(
            names(Lang::Rust, src),
            [
                "struct:Engine",
                "enum:Mode",
                "trait:Run",
                "method:Run::go",
                "impl:Engine",
                "method:Engine::start",
                "impl:Run for Engine",
                "method:Run for Engine::go",
                "mod:inner",
                "method:inner::helper",
                "const:MAX",
                "fn:main",
            ]
        );
    }

    #[test]
    fn typescript_exports_classes_interfaces_and_arrows() {
        let src = "export interface Props { a: string }\nexport type Id = string;\nexport class Store {\n  load() {}\n}\nexport const useThing = () => 1;\nconst notFn = 3;\nexport default function App() {}\nexport enum Color { Red }\n";
        assert_eq!(
            names(Lang::TypeScript, src),
            ["interface:Props", "type:Id", "class:Store", "method:Store::load", "fn:useThing", "fn:App", "enum:Color"]
        );
    }

    #[test]
    fn tsx_and_javascript() {
        assert_eq!(names(Lang::Tsx, "export function View() { return <div/>; }\n"), ["fn:View"]);
        assert_eq!(
            names(Lang::JavaScript, "class A { b() {} }\nfunction c() {}\nmodule.exports = { c };\n"),
            ["class:A", "method:A::b", "fn:c"]
        );
    }

    #[test]
    fn python_functions_classes_and_decorators() {
        let src = "import os\n\n@dataclass\nclass Job:\n    def run(self):\n        pass\n\ndef main():\n    def inner():\n        pass\n";
        assert_eq!(names(Lang::Python, src), ["class:Job", "method:Job::run", "fn:main"]);
    }

    #[test]
    fn language_detection() {
        assert_eq!(language_for("a/b.rs"), Some(Lang::Rust));
        assert_eq!(language_for("x.TSX"), Some(Lang::Tsx));
        assert_eq!(language_for("x.mjs"), Some(Lang::JavaScript));
        assert_eq!(language_for("README.md"), None);
        assert_eq!(language_for("Makefile"), None);
    }
}
