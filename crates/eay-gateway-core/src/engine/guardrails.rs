use serde_json::{json, Value};

/// Masks common leaked API keys/tokens in non-system messages before forwarding upstream.
pub fn redact_secrets_in_body(body: &mut Value) {
    if let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
        redact_secrets_in_messages(msgs);
    }
}

/// Same masking for messages added after request preparation (tool results in the tool loop).
pub fn redact_secrets_in_messages(msgs: &mut [Value]) {
    for m in msgs {
        if m["role"] == "system" || m["role"] == "developer" {
            continue;
        }
        match m.get_mut("content") {
            Some(Value::String(s)) => *s = redact_text(s),
            Some(Value::Array(parts)) => {
                for p in parts {
                    if let Some(t) = p.get_mut("text").and_then(|v| v.as_str().map(redact_text)) {
                        p["text"] = json!(t);
                    }
                }
            }
            _ => {}
        }
    }
}

/// True when `sk-` is just the end of an ordinary word (`task-runner`, `disk-usage`). Tool results are
/// full of those, and masking them would corrupt the code the model reads. Only known words are
/// exempt, so a key glued to other text (`\nsk-…`, `%3Dsk-…`, ANSI codes) is still masked.
fn ends_a_word(before: &str, prefix: &str) -> bool {
    const WORD_STEMS: &[&str] = &["ta", "di", "ri", "de", "ma", "fla", "kio"];
    if !prefix.starts_with("sk-") {
        return false;
    }
    let tail = before.rsplit(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("").to_ascii_lowercase();
    tail == "a" || WORD_STEMS.iter().any(|w| tail.ends_with(w))
}

/// Masks common API key and token formats in `input`.
pub fn redact_text(input: &str) -> String {
    const PREFIXES: &[&str] = &["sk-proj-", "sk-ant-", "sk-", "ghp_", "gho_", "AIza", "AKIA", "xoxb-", "gw-sk-"];
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let earliest = PREFIXES.iter().filter_map(|p| rest.find(p).map(|idx| (idx, *p))).min_by_key(|(idx, _)| *idx);
        let Some((idx, prefix)) = earliest else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        let tok_len = after.find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').unwrap_or(after.len());
        if tok_len >= prefix.len() + 8 && !ends_a_word(&out, prefix) {
            out.push_str(prefix);
            out.push_str("[REDACTED]");
            rest = &after[tok_len..];
        } else {
            out.push_str(prefix);
            rest = &after[prefix.len()..];
        }
    }
    out
}

/// Trims older non-system messages when total character count exceeds `max_chars`,
/// always preserving system instructions and the latest message.
pub fn trim_context_messages(body: &mut Value, max_chars: usize) {
    if max_chars == 0 {
        return;
    }
    let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else { return };
    let msg_len = |m: &Value| m["content"].to_string().len();
    let total: usize = msgs.iter().map(msg_len).sum();
    if total <= max_chars || msgs.len() <= 1 {
        return;
    }

    let mut sys = Vec::new();
    let mut rest = Vec::new();
    for m in msgs.drain(..) {
        if matches!(m["role"].as_str(), Some("system" | "developer")) {
            sys.push(m);
        } else {
            rest.push(m);
        }
    }
    let sys_chars: usize = sys.iter().map(msg_len).sum();
    let budget = max_chars.saturating_sub(sys_chars);

    let mut kept_rev = Vec::new();
    let mut used = 0usize;
    for (i, m) in rest.into_iter().rev().enumerate() {
        let len = msg_len(&m);
        if i == 0 || used + len <= budget {
            used += len;
            kept_rev.push(m);
        } else {
            break;
        }
    }
    kept_rev.reverse();
    msgs.extend(sys);
    msgs.extend(kept_rev);
}

/// Compacts oversized outputs from *older* turns before starting a new turn's tool loop
/// (and periodically during long tool loops) to prevent token context explosions.
///
/// - No-op unless total message characters exceed `48_000` (~12k tokens).
/// - Always preserves all `system`/`developer` messages and the last 4 non-system messages in full.
/// - For older messages, trims large `tool` outputs (> 800 chars) and huge `user`/`assistant`
///   blocks (> 4,000 chars) while keeping head + tail context.
pub fn compact_old_tool_outputs(body: &mut Value) {
    const TRIGGER_CHARS: usize = 48_000;
    const KEEP_RECENT_NON_SYS: usize = 4;
    const TOOL_LIMIT: usize = 800;
    const TEXT_LIMIT: usize = 4_000;

    let Some(msgs) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else { return };
    let total: usize = msgs.iter().map(|m| m["content"].to_string().len()).sum();
    if total <= TRIGGER_CHARS {
        return;
    }

    let non_sys_indices: Vec<usize> =
        msgs.iter().enumerate().filter(|(_, m)| !matches!(m["role"].as_str(), Some("system" | "developer"))).map(|(i, _)| i).collect();
    if non_sys_indices.len() <= KEEP_RECENT_NON_SYS {
        return;
    }
    let cutoff = non_sys_indices.len() - KEEP_RECENT_NON_SYS;

    for &idx in &non_sys_indices[..cutoff] {
        let role = msgs[idx]["role"].as_str().unwrap_or("").to_string();
        let Some(content) = msgs[idx].get("content").and_then(|c| c.as_str()) else { continue };
        let char_count = content.chars().count();
        let (limit, head_n, tail_n, note) = if role == "tool" {
            (TOOL_LIMIT, 300, 180, "from earlier turn; re-read/re-run tool if needed")
        } else {
            (TEXT_LIMIT, 1_500, 600, "from earlier turn")
        };
        if char_count <= limit {
            continue;
        }
        let head: String = content.chars().take(head_n).collect();
        let tail: String = content.chars().skip(char_count.saturating_sub(tail_n)).collect();
        let omitted = char_count.saturating_sub(head_n + tail_n);
        msgs[idx]["content"] = json!(format!("{head}\n\n... [trimmed {omitted} chars {note}] ...\n\n{tail}"));
    }
}
