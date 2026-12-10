//! Lightweight raw import specifier extraction across supported ecosystems.
//!
//! Resolution to concrete repository files happens in [`crate::resolve`].

use crate::Lang;

mod langs;
mod rust;
use langs::*;
use rust::*;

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
