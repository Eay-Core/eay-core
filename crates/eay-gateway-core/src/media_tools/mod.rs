//! Built-in `eay_media` tool server for generating images, audio, and downloadable documents
//! (PDF, DOCX, HTML, CSV, Markdown). Tools are intent-gated in `engine/tool_loop.rs` so they add
//! zero tokens on normal coding turns.

use crate::engine::{ChatOptions, GatewayEngine, PassthroughPayload};
use crate::mcp::McpToolIndex;
use crate::store::{GatewayStore, VirtualKeyRecord};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

mod documents;
pub use documents::*;

pub const MEDIA_SERVER: &str = "eay_media";

/// Directory under the gateway store where generated media/documents are persisted.
pub fn generated_dir(store: &GatewayStore) -> PathBuf {
    store.directory.join("generated")
}

/// Validates a generated asset filename (no traversal, ASCII-safe) and resolves it on disk.
pub fn resolve_generated_file(store: &GatewayStore, filename: &str) -> Option<(PathBuf, &'static str)> {
    if !is_safe_filename(filename) {
        return None;
    }
    let path = generated_dir(store).join(filename);
    if !path.is_file() {
        return None;
    }
    Some((path, mime_for_filename(filename)))
}

fn is_safe_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn mime_for_filename(name: &str) -> &'static str {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "html" | "htm" => "text/html; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Tool schemas for the built-in `eay_media` server.
pub fn tools() -> (Vec<Value>, McpToolIndex) {
    let mut index = McpToolIndex::default();
    let specs: [(&str, &str, Value); 3] = [
        (
            "generate_image",
            "Generate an image from a text prompt using the gateway's connected image provider and save it as a viewable/downloadable asset. After calling this tool, include the returned ```eay-media fenced block in your final reply so the user sees the image inline.",
            json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Detailed visual prompt describing the image to generate." },
                    "model": { "type": "string", "description": "Optional image model ID (e.g. gpt-image-1, dall-e-3, flux-schnell). Omit for default." },
                    "size": { "type": "string", "description": "Optional dimensions such as 1024x1024, 1536x1024, or 1024x1536." },
                    "filename": { "type": "string", "description": "Optional output filename stem (without extension)." }
                },
                "required": ["prompt"]
            }),
        ),
        (
            "generate_audio",
            "Generate spoken audio (TTS) from text using the gateway's connected audio provider and save it as an inline playable/downloadable file. After calling this tool, include the returned ```eay-media fenced block in your final reply.",
            json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The text to synthesize into speech." },
                    "model": { "type": "string", "description": "Optional TTS model ID (e.g. tts-1, tts-1-hd, gpt-4o-mini-tts). Omit for default." },
                    "voice": { "type": "string", "description": "Optional voice name (e.g. alloy, nova, echo, shimmer). Defaults to alloy." },
                    "format": { "type": "string", "enum": ["mp3", "wav"], "description": "Audio format: mp3 (default) or wav." },
                    "filename": { "type": "string", "description": "Optional output filename stem (without extension)." }
                },
                "required": ["text"]
            }),
        ),
        (
            "generate_document",
            "Generate a downloadable document file (PDF, DOCX, HTML, CSV, or Markdown) from structured content and save it as an asset. After calling this tool, include the returned ```eay-media fenced block in your final reply so the user gets an interactive preview and download card.",
            json!({
                "type": "object",
                "properties": {
                    "format": { "type": "string", "enum": ["pdf", "docx", "html", "csv", "md"], "description": "Target document format." },
                    "title": { "type": "string", "description": "Document title." },
                    "content": { "type": "string", "description": "Document body. Use Markdown (# headings, - bullets, paragraphs) for pdf/docx/html/md, or comma-separated rows for csv." },
                    "filename": { "type": "string", "description": "Optional output filename stem (without extension)." }
                },
                "required": ["format", "title", "content"]
            }),
        ),
    ];

    let mut out = Vec::with_capacity(specs.len());
    for (name, desc, params) in specs {
        let shown = index.insert_with(MEDIA_SERVER, name, false);
        out.push(json!({
            "type": "function",
            "function": {
                "name": shown,
                "description": desc,
                "parameters": params,
            }
        }));
    }
    (out, index)
}

/// Executes a built-in `eay_media` tool call.
pub async fn call_tool(
    engine: &GatewayEngine,
    key: Option<&VirtualKeyRecord>,
    opts: &ChatOptions,
    project_root: Option<&str>,
    tool_name: &str,
    args: &Value,
) -> String {
    match tool_name {
        "generate_image" => run_generate_image(engine, key, opts, project_root, args).await,
        "generate_audio" => run_generate_audio(engine, key, opts, project_root, args).await,
        "generate_document" => run_generate_document(&engine.store, project_root, args),
        other => format!("Error: unknown eay_media tool '{other}'"),
    }
}

fn sanitize_stem(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(ch, ' ' | '-' | '_' | '/') && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

fn unique_filename(stem: &str, ext: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let short = &id[..8];
    format!("{stem}-{short}.{ext}")
}

fn save_generated_bytes(
    store: &GatewayStore,
    project_root: Option<&str>,
    filename: &str,
    bytes: &[u8],
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let dir = generated_dir(store);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Error: could not create generated dir: {e}"))?;
    let primary = dir.join(filename);
    std::fs::write(&primary, bytes).map_err(|e| format!("Error: could not write generated file: {e}"))?;

    let mut mirrored = None;
    if let Some(root) = project_root.filter(|r| !r.trim().is_empty()) {
        let proj_dir = Path::new(root).join(".eay").join("generated");
        if std::fs::create_dir_all(&proj_dir).is_ok() {
            let dest = proj_dir.join(filename);
            if std::fs::write(&dest, bytes).is_ok() {
                mirrored = Some(dest);
            }
        }
    }
    Ok((primary, mirrored))
}

fn format_tool_result(card: &Value, saved_path: &Path, mirrored_path: Option<&Path>) -> String {
    let card_json = serde_json::to_string_pretty(card).unwrap_or_else(|_| "{}".into());
    let mut out = format!("Generated successfully.\nSaved to: {}\n", saved_path.display());
    if let Some(m) = mirrored_path {
        out.push_str(&format!("Project copy: {}\n", m.display()));
    }
    out.push_str("\nInclude this exact block in your reply to display the inline preview and download card:\n```eay-media\n");
    out.push_str(&card_json);
    out.push_str("\n```");
    out
}

async fn run_generate_image(
    engine: &GatewayEngine,
    key: Option<&VirtualKeyRecord>,
    opts: &ChatOptions,
    project_root: Option<&str>,
    args: &Value,
) -> String {
    let prompt = args["prompt"].as_str().unwrap_or("").trim();
    if prompt.is_empty() {
        return "Error: 'prompt' is required for generate_image.".into();
    }
    let model = args["model"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("gpt-image-1");
    let size = args["size"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("1024x1024");
    let payload = json!({
        "model": model,
        "prompt": prompt,
        "n": 1,
        "size": size,
    });

    let reply = match engine
        .passthrough_openai_post(key.cloned(), "images/generations", model, PassthroughPayload::Json(payload), opts)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return format!(
                "Error: image generation failed ({e}). Make sure an image-capable provider (e.g. OpenAI, Fal, Replicate, Ideogram, Stability, or Together) is connected in Providers."
            );
        }
    };

    if reply.status >= 400 {
        let snippet = String::from_utf8_lossy(&reply.body);
        return format!("Error: image provider returned HTTP {} ({})", reply.status, snippet.chars().take(400).collect::<String>());
    }

    let (bytes, ext) = if reply.content_type.starts_with("image/") {
        let ext = if reply.content_type.contains("jpeg") || reply.content_type.contains("jpg") {
            "jpg"
        } else if reply.content_type.contains("webp") {
            "webp"
        } else {
            "png"
        };
        (reply.body.to_vec(), ext)
    } else {
        let parsed: Value = match serde_json::from_slice(&reply.body) {
            Ok(v) => v,
            Err(e) => return format!("Error: invalid image response JSON: {e}"),
        };
        let first = parsed.get("data").and_then(Value::as_array).and_then(|arr| arr.first());
        if let Some(b64) = first.and_then(|d| d.get("b64_json")).and_then(Value::as_str) {
            match BASE64.decode(b64.trim()) {
                Ok(b) => {
                    let ext = detect_image_ext(&b);
                    (b, ext)
                }
                Err(e) => return format!("Error: failed to decode image base64: {e}"),
            }
        } else if let Some(url) = first.and_then(|d| d.get("url")).and_then(Value::as_str) {
            match engine.http_client.get(url).send().await {
                Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                    Ok(b) => {
                        let vec = b.to_vec();
                        let ext = detect_image_ext(&vec);
                        (vec, ext)
                    }
                    Err(e) => return format!("Error: failed to read generated image bytes: {e}"),
                },
                Ok(resp) => return format!("Error: failed to download generated image (HTTP {})", resp.status().as_u16()),
                Err(e) => return format!("Error: failed to fetch generated image URL: {e}"),
            }
        } else {
            return "Error: image provider response contained neither b64_json nor url.".into();
        }
    };

    let stem = args["filename"].as_str().map(|s| sanitize_stem(s, "image")).unwrap_or_else(|| sanitize_stem(prompt, "image"));
    let filename = unique_filename(&stem, ext);
    let (saved, mirrored) = match save_generated_bytes(&engine.store, project_root, &filename, &bytes) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let card = json!({
        "kind": "image",
        "title": prompt.chars().take(120).collect::<String>(),
        "prompt": prompt,
        "filename": filename,
        "url": format!("/gateway/generated/{filename}"),
        "mime_type": mime_for_filename(&filename),
        "size_bytes": bytes.len(),
        "model": model,
    });
    format_tool_result(&card, &saved, mirrored.as_deref())
}

fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else {
        "png"
    }
}

async fn run_generate_audio(
    engine: &GatewayEngine,
    key: Option<&VirtualKeyRecord>,
    opts: &ChatOptions,
    project_root: Option<&str>,
    args: &Value,
) -> String {
    let text = args["text"].as_str().unwrap_or("").trim();
    if text.is_empty() {
        return "Error: 'text' is required for generate_audio.".into();
    }
    let model = args["model"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("tts-1");
    let voice = args["voice"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("alloy");
    let format = match args["format"].as_str().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("wav") => "wav",
        _ => "mp3",
    };

    let payload = json!({
        "model": model,
        "input": text,
        "voice": voice,
        "response_format": format,
    });

    let reply = match engine.passthrough_openai_post(key.cloned(), "audio/speech", model, PassthroughPayload::Json(payload), opts).await {
        Ok(r) => r,
        Err(e) => {
            return format!(
                "Error: audio generation failed ({e}). Make sure a TTS-capable provider (e.g. OpenAI or ElevenLabs) is connected in Providers."
            );
        }
    };

    if reply.status >= 400 {
        let snippet = String::from_utf8_lossy(&reply.body);
        return format!("Error: audio provider returned HTTP {} ({})", reply.status, snippet.chars().take(400).collect::<String>());
    }

    let bytes = reply.body.to_vec();
    if bytes.is_empty() {
        return "Error: audio provider returned an empty response.".into();
    }

    let stem = args["filename"].as_str().map(|s| sanitize_stem(s, "audio")).unwrap_or_else(|| sanitize_stem(text, "audio"));
    let filename = unique_filename(&stem, format);
    let (saved, mirrored) = match save_generated_bytes(&engine.store, project_root, &filename, &bytes) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let card = json!({
        "kind": "audio",
        "title": text.chars().take(120).collect::<String>(),
        "filename": filename,
        "url": format!("/gateway/generated/{filename}"),
        "mime_type": mime_for_filename(&filename),
        "size_bytes": bytes.len(),
        "voice": voice,
        "model": model,
    });
    format_tool_result(&card, &saved, mirrored.as_deref())
}

fn run_generate_document(store: &GatewayStore, project_root: Option<&str>, args: &Value) -> String {
    let fmt = args["format"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    let title = args["title"].as_str().unwrap_or("Document").trim();
    let content = args["content"].as_str().unwrap_or("");
    if content.trim().is_empty() {
        return "Error: 'content' is required for generate_document.".into();
    }

    let (ext, bytes) = match fmt.as_str() {
        "pdf" => ("pdf", build_pdf_document(title, content)),
        "docx" => ("docx", build_docx_document(title, content)),
        "html" | "htm" => ("html", build_html_document(title, content).into_bytes()),
        "csv" => ("csv", content.as_bytes().to_vec()),
        "md" | "markdown" => {
            let md = if content.trim_start().starts_with('#') { content.to_string() } else { format!("# {title}\n\n{content}\n") };
            ("md", md.into_bytes())
        }
        other => return format!("Error: unsupported document format '{other}'. Use pdf, docx, html, csv, or md."),
    };

    let stem = args["filename"].as_str().map(|s| sanitize_stem(s, "document")).unwrap_or_else(|| sanitize_stem(title, "document"));
    let filename = unique_filename(&stem, ext);
    let (saved, mirrored) = match save_generated_bytes(store, project_root, &filename, &bytes) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let preview: String = content.chars().take(280).collect();
    let card = json!({
        "kind": "document",
        "format": ext,
        "title": title,
        "filename": filename,
        "url": format!("/gateway/generated/{filename}"),
        "mime_type": mime_for_filename(&filename),
        "size_bytes": bytes.len(),
        "preview": preview,
    });
    format_tool_result(&card, &saved, mirrored.as_deref())
}

// ── Pure-Rust PDF 1.4 generator ─────────────────────────────────────────────

#[cfg(test)]
mod tests;
