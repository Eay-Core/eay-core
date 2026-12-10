pub(super) fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

pub(super) fn rust_module_dir(file_path: &str) -> String {
    let dir = parent_dir(file_path);
    let name = file_path.rsplit('/').next().unwrap_or(file_path);
    if name == "lib.rs" || name == "main.rs" || name == "mod.rs" {
        dir.to_string()
    } else if let Some(stem) = name.strip_suffix(".rs") {
        join_rel(dir, stem)
    } else {
        dir.to_string()
    }
}

pub(super) fn join_rel(base: &str, rel: &str) -> String {
    let combined = if base.is_empty() {
        rel.to_string()
    } else if rel.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{rel}")
    };
    normalize_path(&combined)
}

pub(super) fn normalize_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut stack: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

pub(super) fn match_wildcard<'a>(pattern: &str, text: &'a str) -> Option<Option<&'a str>> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        if text.starts_with(prefix) && text.ends_with(suffix) && text.len() >= prefix.len() + suffix.len() {
            return Some(Some(&text[prefix.len()..text.len() - suffix.len()]));
        }
        None
    } else if pattern == text {
        Some(None)
    } else {
        None
    }
}

pub(super) fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Strips `//`, `/* ... */` comments and trailing commas from JSONC (`tsconfig.json`).
pub(super) fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            no_comments.push('"');
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                no_comments.push(c as char);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    no_comments.push(bytes[i] as char);
                    i += 1;
                } else if c == b'"' {
                    break;
                }
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() {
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
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        let start = i;
        i += 1;
        while i < bytes.len() && !input.is_char_boundary(i) {
            i += 1;
        }
        no_comments.push_str(&input[start..i]);
    }

    // Remove trailing commas before `}` or `]` outside strings.
    let nb = no_comments.as_bytes();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    let mut in_str = false;
    while j < nb.len() {
        let b = nb[j];
        if in_str {
            out.push(b as char);
            j += 1;
            if b == b'\\' && j < nb.len() {
                out.push(nb[j] as char);
                j += 1;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            j += 1;
            continue;
        }
        if b == b',' {
            let mut k = j + 1;
            while k < nb.len() && nb[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nb.len() && (nb[k] == b'}' || nb[k] == b']') {
                j += 1;
                continue;
            }
        }
        let start = j;
        j += 1;
        while j < nb.len() && !no_comments.is_char_boundary(j) {
            j += 1;
        }
        out.push_str(&no_comments[start..j]);
    }
    out
}
