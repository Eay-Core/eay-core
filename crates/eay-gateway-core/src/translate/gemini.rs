use super::extract_text;
use super::media::{extract_file_part, extract_image_part, infer_mime, parse_data_url};
use serde_json::{json, Value};
use uuid::Uuid;

fn gemini_user_parts(content: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    match content {
        Value::String(t) => out.push(json!({ "text": t })),
        Value::Array(parts) => {
            for p in parts {
                if let Some(t) = p.as_str() {
                    out.push(json!({ "text": t }));
                } else if matches!(p["type"].as_str(), Some("text" | "input_text")) {
                    out.push(json!({ "text": p["text"].as_str().unwrap_or("") }));
                } else if let Some((url, _)) = extract_image_part(p) {
                    if let Some((mime, data)) = parse_data_url(url) {
                        out.push(json!({ "inlineData": { "mimeType": mime, "data": data } }));
                    } else if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("gs://") {
                        out.push(json!({ "fileData": { "mimeType": infer_mime(url, "image/png"), "fileUri": url } }));
                    }
                } else if p["type"] == "video_url" {
                    let url = p["video_url"]["url"].as_str().or_else(|| p["video_url"].as_str()).unwrap_or("");
                    if let Some((mime, data)) = parse_data_url(url) {
                        out.push(json!({ "inlineData": { "mimeType": mime, "data": data } }));
                    } else if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("gs://") {
                        out.push(json!({ "fileData": { "mimeType": infer_mime(url, "video/mp4"), "fileUri": url } }));
                    }
                } else if p["type"] == "input_audio" {
                    if let Some(data) = p["input_audio"]["data"].as_str().filter(|s| !s.is_empty()) {
                        let fmt = p["input_audio"]["format"].as_str().unwrap_or("mp3");
                        let mime = match fmt {
                            "wav" => "audio/wav",
                            "ogg" => "audio/ogg",
                            _ => "audio/mpeg",
                        };
                        out.push(json!({ "inlineData": { "mimeType": mime, "data": data } }));
                    }
                } else if let Some((data_or_url, filename, explicit_mime)) = extract_file_part(p) {
                    if let Some((mime, data)) = parse_data_url(data_or_url) {
                        out.push(json!({ "inlineData": { "mimeType": mime, "data": data } }));
                    } else if data_or_url.starts_with("http://") || data_or_url.starts_with("https://") || data_or_url.starts_with("gs://")
                    {
                        let mime = explicit_mime.unwrap_or_else(|| infer_mime(filename.unwrap_or(data_or_url), "application/pdf"));
                        out.push(json!({ "fileData": { "mimeType": mime, "fileUri": data_or_url } }));
                    } else {
                        let mime = explicit_mime.unwrap_or_else(|| infer_mime(filename.unwrap_or(""), "application/pdf"));
                        out.push(json!({ "inlineData": { "mimeType": mime, "data": data_or_url } }));
                    }
                }
            }
        }
        _ => {}
    }
    if out.is_empty() {
        out.push(json!({ "text": "" }));
    }
    out
}

/// Gemini 3 replaced `thinkingBudget` with `thinkingLevel`, and Gemini 4 rejects the budget. Up to 2.5 it is
/// the other way around.
fn takes_thinking_level(model: &str) -> bool {
    model.to_ascii_lowercase().split_once("gemini-").is_some_and(|(_, v)| !v.starts_with(['1', '2']))
}

pub fn openai_to_gemini(body: &Value, model: &str, project: Option<&str>) -> Value {
    let msgs = body.get("messages").and_then(|m| m.as_array()).cloned().unwrap_or_default();
    let name_of = |id: &str| -> String {
        for m in &msgs {
            for c in m.get("tool_calls").and_then(|t| t.as_array()).into_iter().flatten() {
                if c["id"].as_str() == Some(id) {
                    return c["function"]["name"].as_str().unwrap_or("tool").to_string();
                }
            }
        }
        "tool".into()
    };
    // Antigravity also serves Claude in this format, and Claude requires the call ids that Gemini does without.
    let with_id = |mut part: Value, id: &Value| {
        if model.contains("claude") {
            part["id"] = id.clone();
        }
        part
    };
    let mut sys = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    for m in &msgs {
        let role = m["role"].as_str().unwrap_or("");
        let text = extract_text(m.get("content").unwrap_or(&Value::Null));
        let (grole, parts) = match role {
            "system" | "developer" => {
                if !text.is_empty() {
                    sys.push(text);
                }
                continue;
            }
            "tool" => {
                let resp = serde_json::from_str::<Value>(&text).ok().filter(|v| v.is_object()).unwrap_or(json!({ "result": text }));
                let part = json!({ "name": name_of(m["tool_call_id"].as_str().unwrap_or("")), "response": resp });
                ("user", vec![json!({ "functionResponse": with_id(part, &m["tool_call_id"]) })])
            }
            "assistant" => {
                let mut p = Vec::new();
                if !text.is_empty() {
                    p.push(json!({ "text": text }));
                }
                for c in m.get("tool_calls").and_then(|t| t.as_array()).into_iter().flatten() {
                    let args: Value = serde_json::from_str(c["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                    p.push(json!({ "functionCall": with_id(json!({ "name": c["function"]["name"], "args": args }), &c["id"]) }));
                }
                ("model", p)
            }
            _ => ("user", gemini_user_parts(m.get("content").unwrap_or(&Value::Null))),
        };
        if parts.is_empty() {
            continue;
        }
        // Gemini needs alternating turns: merge same-role neighbours.
        match contents.last_mut() {
            Some(last) if last["role"] == grole => {
                if let Some(existing) = last["parts"].as_array_mut() {
                    existing.extend(parts);
                }
            }
            _ => contents.push(json!({ "role": grole, "parts": parts })),
        }
    }
    let mut request = json!({ "contents": contents, "generationConfig": {} });
    if !sys.is_empty() {
        request["systemInstruction"] = json!({ "parts": [{ "text": sys.join("\n\n") }] });
    }
    if let Some(mt) = body.get("max_tokens").or_else(|| body.get("max_completion_tokens")) {
        request["generationConfig"]["maxOutputTokens"] = mt.clone();
    }
    if let Some(t) = body.get("temperature") {
        request["generationConfig"]["temperature"] = t.clone();
    }
    if let Some(effort) = super::reasoning_effort(body) {
        request["generationConfig"]["thinkingConfig"] = if takes_thinking_level(model) {
            // LOW to HIGH is the range every one of these models accepts.
            let level = match effort {
                "minimal" | "low" => "LOW",
                "medium" => "MEDIUM",
                _ => "HIGH",
            };
            json!({ "thinkingLevel": level, "includeThoughts": true })
        } else {
            let budget = body["thinking_budget_tokens"].as_u64().unwrap_or_else(|| super::effort_to_budget(effort));
            json!({ "thinkingBudget": budget.min(24_576), "includeThoughts": true })
        };
    }
    let decls: Vec<Value> = body
        .get("tools")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| t.get("function"))
        .map(|f| {
            let params = f.get("parameters").map(sanitize_gemini_schema).unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            json!({
                "name": f["name"],
                "description": f.get("description").cloned().unwrap_or(json!("")),
                "parameters": params,
            })
        })
        .collect();
    if !decls.is_empty() {
        request["tools"] = json!([{ "functionDeclarations": decls }]);
    }
    json!({ "model": model, "project": project, "request": request })
}

/// Recursively sanitizes a JSON Schema (e.g. from Notion/Linear/GitHub MCP tools) into the strict
/// OpenAPI 3.0 Schema subset accepted by Gemini / Antigravity `functionDeclarations[].parameters`.
fn sanitize_gemini_schema(v: &Value) -> Value {
    let Some(obj) = v.as_object() else {
        return json!({ "type": "object", "properties": {} });
    };

    // Unwrap `anyOf` / `oneOf` unions (e.g. `[ { type: "string" }, { type: "null" } ]`).
    if let Some(variants) = obj.get("anyOf").or_else(|| obj.get("oneOf")).and_then(|x| x.as_array()) {
        let has_null = variants.iter().any(|b| b.get("type").and_then(|t| t.as_str()) == Some("null"));
        if let Some(primary) = variants.iter().find(|b| b.get("type").and_then(|t| t.as_str()) != Some("null")) {
            let mut out = sanitize_gemini_schema(primary);
            if let Some(m) = out.as_object_mut() {
                if has_null {
                    m.insert("nullable".into(), json!(true));
                }
                if !m.contains_key("description") {
                    if let Some(desc) = obj.get("description") {
                        m.insert("description".into(), desc.clone());
                    }
                }
            }
            return out;
        }
    }

    let mut out = serde_json::Map::new();

    // Normalize `type` (handles `["string", "null"]` arrays and defaults missing type).
    if let Some(t) = obj.get("type") {
        if let Some(s) = t.as_str() {
            if s == "null" {
                out.insert("type".into(), json!("string"));
                out.insert("nullable".into(), json!(true));
            } else {
                out.insert("type".into(), json!(s));
            }
        } else if let Some(arr) = t.as_array() {
            let has_null = arr.iter().any(|x| x.as_str() == Some("null"));
            let primary = arr.iter().filter_map(|x| x.as_str()).find(|s| *s != "null").unwrap_or("string");
            out.insert("type".into(), json!(primary));
            if has_null {
                out.insert("nullable".into(), json!(true));
            }
        }
    } else if obj.contains_key("properties") {
        out.insert("type".into(), json!("object"));
    } else if obj.contains_key("items") {
        out.insert("type".into(), json!("array"));
    } else if let Some(c) = obj.get("const") {
        if let Some(s) = c.as_str() {
            out.insert("type".into(), json!("string"));
            out.insert("enum".into(), json!([s]));
        } else {
            out.insert("type".into(), json!("string"));
        }
    } else {
        out.insert("type".into(), json!("string"));
    }

    for key in ["description", "format", "nullable", "minimum", "maximum", "minItems", "maxItems", "minLength", "maxLength", "pattern"] {
        if let Some(val) = obj.get(key) {
            if !val.is_null() {
                out.insert(key.into(), val.clone());
            }
        }
    }

    // Gemini only allows string values in `enum`.
    if let Some(en) = obj.get("enum").and_then(|e| e.as_array()) {
        let strs: Vec<Value> = en.iter().filter_map(|x| x.as_str().map(|s| json!(s))).collect();
        if !strs.is_empty() {
            out.insert("type".into(), json!("string"));
            out.insert("enum".into(), Value::Array(strs));
        }
    }

    if let Some(props) = obj.get("properties").and_then(|p| p.as_object()) {
        let mut clean_props = serde_json::Map::new();
        for (k, pv) in props {
            clean_props.insert(k.clone(), sanitize_gemini_schema(pv));
        }
        if let Some(req) = obj.get("required").and_then(|r| r.as_array()) {
            let valid_req: Vec<Value> =
                req.iter().filter_map(|r| r.as_str()).filter(|k| clean_props.contains_key(*k)).map(|k| json!(k)).collect();
            if !valid_req.is_empty() {
                out.insert("required".into(), Value::Array(valid_req));
            }
        }
        out.insert("properties".into(), Value::Object(clean_props));
    }

    if out.get("type").and_then(|t| t.as_str()) == Some("array") {
        let items = obj.get("items").map(sanitize_gemini_schema).unwrap_or_else(|| json!({ "type": "string" }));
        out.insert("items".into(), items);
    }

    Value::Object(out)
}

/// Reshapes a Gemini CLI body into what Antigravity's Cloud Code endpoint expects.
pub fn antigravity_envelope(b: &mut Value, default_signature: &str) {
    if b["project"].is_null() {
        // 9router invents a project id when onboarding gave none.
        b["project"] = json!(format!("useful-fuze-{}", &Uuid::new_v4().simple().to_string()[..5]));
    }
    b["userAgent"] = json!("antigravity");
    b["requestId"] = json!(format!("agent/{}/{}/{}/1", Uuid::new_v4(), chrono::Utc::now().timestamp_millis(), Uuid::new_v4()));
    let r = &mut b["request"];
    r["sessionId"] = json!(Uuid::new_v4().to_string());
    if let Some(n) = r["generationConfig"]["maxOutputTokens"].as_u64() {
        r["generationConfig"]["maxOutputTokens"] = json!(n.min(64_000));
    }
    if r["tools"].is_array() {
        r["toolConfig"] = json!({ "functionCallingConfig": { "mode": "VALIDATED" } });
        for d in r["tools"][0]["functionDeclarations"].as_array_mut().into_iter().flatten() {
            let clean: String = d["name"]
                .as_str()
                .unwrap_or("tool")
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || "_.:-".contains(c) { c } else { '_' })
                .take(64)
                .collect();
            d["name"] = json!(clean);
        }
    }
    sign_function_calls(b, default_signature);
}

/// Gemini 3 and later reject a model turn whose first function call has no thought signature.
/// shortcut: always a stand-in, which Google says costs some quality; keep the real signatures from the
/// replies if tool runs turn out worse than in the official client.
pub fn sign_function_calls(b: &mut Value, default_signature: &str) {
    for turn in b["request"]["contents"].as_array_mut().into_iter().flatten() {
        let mut first = true;
        for part in turn["parts"].as_array_mut().into_iter().flatten() {
            if part.get("functionCall").is_some() {
                if first && part.get("thoughtSignature").is_none() {
                    part["thoughtSignature"] = json!(default_signature);
                }
                first = false;
            }
        }
    }
}
