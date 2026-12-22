//! How much of a stored conversation goes into the prompt. Storage keeps all of it.

use super::policy::clip_chars;
use serde_json::{json, Value};

/// Messages always sent, when the conversation has that many.
const WINDOW: usize = 40;
/// The window grows by this many messages before it moves, so the prompt prefix stays the same (and
/// cached upstream) for several turns in a row.
const STEP: usize = 20;
/// Older user requests quoted in the note that stands in for the dropped part.
const OUTLINE_REQUESTS: usize = 10;
const OUTLINE_CHARS: usize = 200;

/// How many stored messages come before what the client sent. Some clients send only what is new, others
/// repeat the conversation (or the current turn) on every request; a repeated part must be neither sent
/// nor stored twice. It is recognised by its user messages: the stored ones from some point on are the
/// ones `incoming` starts with. Assistant text is not compared, a client may keep it differently.
pub(super) fn stored_before(stored: &[Value], incoming: &[Value]) -> usize {
    let is_user = |m: &Value| m["role"] == "user";
    // A lone new message such as "yes" may equal the last one without being a repeat.
    if !incoming.first().is_some_and(is_user) || !incoming.iter().any(|m| m["role"] == "assistant") {
        return stored.len();
    }
    let text = |m: &Value| crate::translate::extract_text(&m["content"]);
    let sent: Vec<String> = incoming.iter().filter(|m| is_user(m)).map(text).collect();
    let kept: Vec<(usize, String)> = stored.iter().enumerate().filter(|(_, m)| is_user(m)).map(|(i, m)| (i, text(m))).collect();
    (0..kept.len())
        .find(|&from| kept.len() - from <= sent.len() && kept[from..].iter().zip(&sent).all(|((_, a), b)| a == b))
        .map_or(stored.len(), |from| kept[from].0)
}

/// The recent part of `history`, after a note about what was left out.
pub(super) fn prompt_window(mut history: Vec<Value>) -> Vec<Value> {
    let start = window_start(&history);
    let recent = history.split_off(start);
    if history.is_empty() {
        return recent;
    }
    let mut out = vec![omission_note(&history)];
    out.extend(recent);
    out
}

fn window_start(history: &[Value]) -> usize {
    let role = |i: usize| history.get(i).and_then(|m| m["role"].as_str()).unwrap_or("");
    let cut = history.len().saturating_sub(WINDOW) / STEP * STEP;
    // Start at a user turn if one is near. A user message can also sit between a call and its result.
    let turn = (cut..cut + STEP).find(|&i| cut == 0 || (role(i) == "user" && role(i + 1) != "tool"));
    // Otherwise a long agent run: go back to the message that made the calls.
    let start = turn.unwrap_or_else(|| (0..cut).rev().find(|&i| role(i) == "assistant").unwrap_or(0));
    // Sessions trimmed by older versions can begin with results whose call is gone.
    (start..history.len()).find(|&i| role(i) != "tool").unwrap_or(history.len())
}

/// A user message, not a system one: the prompt must open with a user turn for some providers, and
/// secret redaction covers it.
fn omission_note(dropped: &[Value]) -> Value {
    let requests: Vec<String> = dropped
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| crate::translate::extract_text(&m["content"]))
        .filter(|t| !t.trim().is_empty())
        .map(|t| format!("- {}", clip_chars(&t.split_whitespace().collect::<Vec<_>>().join(" "), OUTLINE_CHARS)))
        .collect();
    let mut text = format!("[Earlier conversation: {} older messages are not included here.", dropped.len());
    if !requests.is_empty() {
        let latest = &requests[requests.len().saturating_sub(OUTLINE_REQUESTS)..];
        text.push_str(&format!(" The user's latest requests in that part:\n{}\n", latest.join("\n")));
    }
    text.push_str("Ask the user if you need a detail from it.]");
    json!({ "role": "user", "content": text })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(turns: usize) -> Vec<Value> {
        (0..turns)
            .flat_map(|i| {
                [json!({ "role": "user", "content": format!("q{i}") }), json!({ "role": "assistant", "content": format!("a{i}") })]
            })
            .collect()
    }

    fn call(id: usize) -> [Value; 2] {
        [
            json!({ "role": "assistant", "tool_calls": [{ "id": format!("c{id}") }] }),
            json!({ "role": "tool", "tool_call_id": format!("c{id}"), "content": "out" }),
        ]
    }

    #[test]
    fn a_short_conversation_is_sent_whole() {
        assert_eq!(prompt_window(chat(20)), chat(20));
        assert!(prompt_window(vec![]).is_empty());
    }

    #[test]
    fn a_client_that_repeats_the_conversation_is_recognised() {
        let stored = chat(3);
        let with = |turns: usize, new: &str| [chat(turns), vec![json!({ "role": "user", "content": new })]].concat();
        assert_eq!(stored_before(&stored, &with(3, "next")), 0, "the whole conversation");
        assert_eq!(stored_before(&stored, &with(3, "next")[4..]), 4, "only the current turn");
        assert_eq!(stored_before(&stored, &with(0, "q2")), 6, "one new message, even with the same text");
        assert_eq!(stored_before(&stored, &with(1, "other")), 6, "an edited branch is added, nothing is lost");
        assert_eq!(stored_before(&[], &with(2, "x")), 0);
    }

    #[test]
    fn dropped_messages_are_outlined_and_the_window_moves_in_steps() {
        let sent = prompt_window(chat(35));
        let note = sent[0]["content"].as_str().unwrap();
        assert!(note.contains("20 older messages") && note.contains("- q9") && !note.contains("q10"), "{note}");
        assert_eq!(sent[1]["content"], "q10");
        assert_eq!(sent.last().unwrap()["content"], "a34");
        // The next turn only adds to the prompt; its beginning does not change.
        assert_eq!(prompt_window(chat(36))[..sent.len()], sent[..]);
    }

    #[test]
    fn the_window_never_starts_with_an_orphaned_tool_result() {
        // One user request followed by a long run of client-side tool calls.
        for calls in 20..80 {
            let mut history = chat(3);
            history.push(json!({ "role": "user", "content": "work" }));
            history.extend((0..calls).flat_map(call));
            let sent = prompt_window(history);
            let first_kept = if sent[0]["content"].as_str().is_some_and(|c| c.starts_with("[Earlier")) { 1 } else { 0 };
            assert_ne!(sent[first_kept]["role"], "tool", "{calls} calls");
            assert!(sent.len() >= 40, "{calls} calls: {}", sent.len());
        }
        // Text the client sent along with the result comes before it.
        let mut history = chat(9);
        history.extend([call(1)[0].clone(), json!({ "role": "user", "content": "note" }), call(1)[1].clone()]);
        history.insert(0, json!({ "role": "user", "content": "hi" }));
        history.extend(chat(20));
        let sent = prompt_window(history);
        assert_eq!(sent[1]["content"], "q0", "{}", sent[1]);
    }

    #[test]
    fn a_session_cut_by_an_older_version_loses_its_orphaned_result() {
        let mut history = vec![call(1)[1].clone()];
        history.extend(chat(2));
        let sent = prompt_window(history);
        assert_eq!(sent[1]["content"], "q0");
    }
}
