use super::*;

pub(super) fn extract_js_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_python_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_go_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_jvm_imports(source: &str, kind: ImportKind) -> Vec<RawImport> {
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

pub(super) fn extract_csharp_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_php_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_ruby_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_dart_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_c_includes(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_swift_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_scala_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_elixir_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_lua_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_zig_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_solidity_imports(source: &str) -> Vec<RawImport> {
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

pub(super) fn extract_proto_imports(source: &str) -> Vec<RawImport> {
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
