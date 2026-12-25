//! Shortens the output of common commands in tool results before a request goes upstream.
//!
//! The command decides, never the look of the text: a file that is read stays as it is. The same text
//! always gets the same result, so what a provider has cached stays valid in later turns.

mod filters;
mod rtk;

use serde_json::{value::RawValue, Value};
use std::collections::{BTreeMap, HashMap};

/// Tells the model how to get the rest: a command with a pipe is left alone.
const NOTE: &str = "\n[shortened by eay-gateway; add \"| cat\" to the command for the full output]";
/// Below this, the note costs more than a filter saves.
const MIN_CHARS: usize = 200;

/// A shorter text for one tool result.
struct Edit {
    message: usize,
    /// JSON pointer inside the message.
    path: String,
    text: String,
    saved: usize,
}

/// Shortens tool results in a chat body, OpenAI or Anthropic style. Returns the characters saved.
pub fn apply(body: &mut Value) -> usize {
    let edits = edits(body);
    let mut saved = 0;
    for edit in edits {
        if let Some(text) = body["messages"][edit.message].pointer_mut(&edit.path) {
            *text = Value::String(edit.text);
            saved += edit.saved;
        }
    }
    saved
}

/// The same for a body that is passed on as text: everything but the shortened results stays as it was.
/// `body` is `raw` parsed. None when there is nothing to shorten.
pub fn apply_raw(raw: &str, body: &Value) -> Option<(String, usize)> {
    let edits = edits(body);
    if edits.is_empty() {
        return None;
    }
    let root: BTreeMap<String, &RawValue> = serde_json::from_str(raw).ok()?;
    let messages: Vec<&RawValue> = serde_json::from_str(root.get("messages")?.get()).ok()?;
    let mut out = String::with_capacity(raw.len());
    let (mut done, mut saved) = (0, 0);
    // Edits are in the order of the messages and their parts, but keys may come in any order.
    let mut found: Vec<(usize, usize, Edit)> = Vec::new();
    for edit in edits {
        let old = edit.path.split('/').skip(1).try_fold(*messages.get(edit.message)?, child)?.get();
        let start = (old.as_ptr() as usize).checked_sub(raw.as_ptr() as usize)?;
        found.push((start, start + old.len(), edit));
    }
    found.sort_by_key(|(start, ..)| *start);
    for (start, end, edit) in found {
        out.push_str(raw.get(done..start)?);
        out.push_str(&serde_json::to_string(&edit.text).ok()?);
        (done, saved) = (end, saved + edit.saved);
    }
    out.push_str(raw.get(done..)?);
    Some((out, saved))
}

fn child<'a>(node: &'a RawValue, step: &str) -> Option<&'a RawValue> {
    match step.parse::<usize>() {
        Ok(i) => serde_json::from_str::<Vec<&RawValue>>(node.get()).ok()?.get(i).copied(),
        Err(_) => serde_json::from_str::<BTreeMap<String, &RawValue>>(node.get()).ok()?.get(step).copied(),
    }
}

fn edits(body: &Value) -> Vec<Edit> {
    let mut commands: HashMap<&str, String> = HashMap::new();
    let mut edits = Vec::new();
    for (message, m) in body["messages"].as_array().into_iter().flatten().enumerate() {
        for call in m["tool_calls"].as_array().into_iter().flatten() {
            let input = call["function"]["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or_default();
            remember(&mut commands, &call["id"], &input);
        }
        if m["role"] == "tool" {
            shorten_result(m, "", &commands, &m["tool_call_id"], message, &mut edits);
        }
        for (i, part) in m["content"].as_array().into_iter().flatten().enumerate() {
            if part["type"] == "tool_use" {
                remember(&mut commands, &part["id"], &part["input"]);
            } else if part["type"] == "tool_result" {
                shorten_result(part, &format!("/content/{i}"), &commands, &part["tool_use_id"], message, &mut edits);
            }
        }
    }
    edits
}

/// Notes the command of a call. Some clients count their ids from zero every turn, so the last one wins.
fn remember<'a>(commands: &mut HashMap<&'a str, String>, id: &'a Value, input: &Value) {
    let Some(id) = id.as_str() else { return };
    let command = ["command", "cmd", "CommandLine"].iter().map(|k| &input[*k]).find_map(|c| match c {
        Value::String(s) => Some(s.clone()),
        // Codex: ["bash", "-lc", "git status"]
        Value::Array(words) => match words.iter().map(|w| w.as_str()).collect::<Option<Vec<_>>>()?.as_slice() {
            [_, "-c" | "-lc", script] => Some(script.to_string()),
            _ => None,
        },
        _ => None,
    });
    match command {
        Some(c) => commands.insert(id, c),
        None => commands.remove(id),
    };
}

fn shorten_result(result: &Value, at: &str, commands: &HashMap<&str, String>, id: &Value, message: usize, edits: &mut Vec<Edit>) {
    let Some(command) = id.as_str().and_then(|id| commands.get(id)) else { return };
    if result["is_error"] == true || signed(result) {
        return;
    }
    let mut add = |path: String, old: &str| {
        if let Some(text) = shorten(command, old) {
            edits.push(Edit { message, path, saved: old.chars().count().saturating_sub(text.chars().count()), text });
        }
    };
    match &result["content"] {
        Value::String(text) => add(format!("{at}/content"), text),
        Value::Array(parts) => {
            for (i, part) in parts.iter().enumerate().filter(|(_, p)| !signed(p)) {
                if let Some(text) = part["text"].as_str() {
                    add(format!("{at}/content/{i}/text"), text);
                }
            }
        }
        _ => {}
    }
}

fn signed(value: &Value) -> bool {
    value.as_object().is_some_and(|o| o.keys().any(|k| k.to_ascii_lowercase().contains("signature")))
}

/// A shorter version of what `command` printed; None to keep the text.
fn shorten(command: &str, output: &str) -> Option<String> {
    if output.len() < MIN_CHARS {
        return None;
    }
    let filter = filters::for_command(command)?;
    // Codex and Antigravity wrap the output: {"output":"…","metadata":{"exit_code":0}}
    if let Ok(Value::Object(mut wrapped)) = serde_json::from_str::<Value>(output) {
        if wrapped.contains_key("error") || wrapped.get("metadata").is_some_and(|m| m["exit_code"].as_i64().unwrap_or(0) != 0) {
            return None;
        }
        let text = shorten(command, wrapped.get("output")?.as_str()?)?;
        wrapped.insert("output".into(), text.into());
        return serde_json::to_string(&wrapped).ok().filter(|t| t.len() < output.len());
    }
    if failed(output) {
        return None;
    }
    Some(filter(output)? + NOTE).filter(|text| text.len() < output.len())
}

/// Tools without an error flag start with a line such as `Exit code: 1`.
fn failed(output: &str) -> bool {
    output.lines().take(5).any(|line| {
        let line = line.to_ascii_lowercase();
        let code = ["exit code", "exited with code"].iter().find_map(|p| line.split_once(p)).map(|(_, rest)| rest);
        code.is_some_and(|c| !matches!(c.trim_matches(|c: char| !c.is_ascii_digit() && c != '-'), "0" | ""))
    })
}

#[cfg(test)]
mod tests;
