//! Built-in `eay_media` tool server for generating images, audio, and downloadable documents
//! (PDF, DOCX, HTML, CSV, Markdown). Tools are intent-gated in `engine/tool_loop.rs` so they add
//! zero tokens on normal coding turns.

use crate::engine::{GatewayEngine, PassthroughPayload};
use crate::mcp::McpToolIndex;
use crate::store::{GatewayStore, VirtualKeyRecord};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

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
    project_root: Option<&str>,
    tool_name: &str,
    args: &Value,
) -> String {
    match tool_name {
        "generate_image" => run_generate_image(engine, key, project_root, args).await,
        "generate_audio" => run_generate_audio(engine, key, project_root, args).await,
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
    if trimmed.is_empty() { fallback.to_string() } else { trimmed }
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
    let mut out = format!(
        "Generated successfully.\nSaved to: {}\n",
        saved_path.display()
    );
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
        .passthrough_openai_post(key.cloned(), "images/generations", model, PassthroughPayload::Json(payload))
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

    let stem = args["filename"]
        .as_str()
        .map(|s| sanitize_stem(s, "image"))
        .unwrap_or_else(|| sanitize_stem(prompt, "image"));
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

    let reply = match engine
        .passthrough_openai_post(key.cloned(), "audio/speech", model, PassthroughPayload::Json(payload))
        .await
    {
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

    let stem = args["filename"]
        .as_str()
        .map(|s| sanitize_stem(s, "audio"))
        .unwrap_or_else(|| sanitize_stem(text, "audio"));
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
            let md = if content.trim_start().starts_with('#') {
                content.to_string()
            } else {
                format!("# {title}\n\n{content}\n")
            };
            ("md", md.into_bytes())
        }
        other => return format!("Error: unsupported document format '{other}'. Use pdf, docx, html, csv, or md."),
    };

    let stem = args["filename"]
        .as_str()
        .map(|s| sanitize_stem(s, "document"))
        .unwrap_or_else(|| sanitize_stem(title, "document"));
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

#[derive(Clone)]
struct PdfLine {
    text: String,
    bold: bool,
    size: f32,
    leading: f32,
    indent: f32,
    space_before: f32,
}

fn to_pdf_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '—' | '–' => out.push('-'),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            '•' => out.push('*'),
            '…' => out.push_str("..."),
            '\t' => out.push_str("    "),
            c if c.is_ascii() && (c >= ' ' || c == '\n') => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

fn escape_pdf_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in to_pdf_ascii(s).chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' | '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn wrap_words(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= max_chars {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn strip_inline_md(s: &str) -> String {
    s.replace("**", "").replace("__", "").replace('`', "")
}

/// Builds a multi-page PDF 1.4 document with Helvetica / Helvetica-Bold typography.
pub fn build_pdf_document(title: &str, markdown: &str) -> Vec<u8> {
    let mut layout: Vec<PdfLine> = Vec::new();

    // Title header
    for wrapped in wrap_words(&strip_inline_md(title), 46) {
        layout.push(PdfLine { text: wrapped, bold: true, size: 18.0, leading: 24.0, indent: 0.0, space_before: 0.0 });
    }
    layout.push(PdfLine { text: String::new(), bold: false, size: 10.0, leading: 10.0, indent: 0.0, space_before: 0.0 });

    for raw in markdown.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            layout.push(PdfLine { text: String::new(), bold: false, size: 10.5, leading: 8.0, indent: 0.0, space_before: 0.0 });
            continue;
        }
        if trimmed.starts_with("### ") {
            let txt = strip_inline_md(trimmed.trim_start_matches("### "));
            for (i, w) in wrap_words(&txt, 68).into_iter().enumerate() {
                layout.push(PdfLine {
                    text: w,
                    bold: true,
                    size: 12.0,
                    leading: 16.0,
                    indent: 0.0,
                    space_before: if i == 0 { 8.0 } else { 0.0 },
                });
            }
        } else if trimmed.starts_with("## ") {
            let txt = strip_inline_md(trimmed.trim_start_matches("## "));
            for (i, w) in wrap_words(&txt, 60).into_iter().enumerate() {
                layout.push(PdfLine {
                    text: w,
                    bold: true,
                    size: 13.5,
                    leading: 18.0,
                    indent: 0.0,
                    space_before: if i == 0 { 10.0 } else { 0.0 },
                });
            }
        } else if trimmed.starts_with("# ") {
            let txt = strip_inline_md(trimmed.trim_start_matches("# "));
            if txt.eq_ignore_ascii_case(title.trim()) {
                continue;
            }
            for (i, w) in wrap_words(&txt, 54).into_iter().enumerate() {
                layout.push(PdfLine {
                    text: w,
                    bold: true,
                    size: 15.0,
                    leading: 20.0,
                    indent: 0.0,
                    space_before: if i == 0 { 12.0 } else { 0.0 },
                });
            }
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            let txt = strip_inline_md(item);
            for (i, w) in wrap_words(&txt, 74).into_iter().enumerate() {
                let prefix = if i == 0 { "- " } else { "  " };
                layout.push(PdfLine {
                    text: format!("{prefix}{w}"),
                    bold: false,
                    size: 10.5,
                    leading: 15.0,
                    indent: 12.0,
                    space_before: 0.0,
                });
            }
        } else {
            let txt = strip_inline_md(trimmed);
            for w in wrap_words(&txt, 82) {
                layout.push(PdfLine { text: w, bold: false, size: 10.5, leading: 15.0, indent: 0.0, space_before: 0.0 });
            }
        }
    }

    // Paginate into Letter pages (612 x 792 pt, margins 54 pt)
    const PAGE_W: f32 = 612.0;
    const PAGE_H: f32 = 792.0;
    const MARGIN_X: f32 = 54.0;
    const TOP_Y: f32 = 738.0;
    const BOTTOM_Y: f32 = 60.0;

    let mut pages: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut y = TOP_Y;

    for item in &layout {
        let needed = item.space_before + item.leading;
        if y - needed < BOTTOM_Y && !cur.is_empty() {
            pages.push(std::mem::take(&mut cur));
            y = TOP_Y;
        }
        y -= item.space_before;
        if !item.text.is_empty() {
            let font = if item.bold { "/F2" } else { "/F1" };
            let x = MARGIN_X + item.indent;
            let escaped = escape_pdf_string(&item.text);
            cur.push_str(&format!("BT {font} {:.1} Tf 1 0 0 1 {:.1} {:.1} Tm ({escaped}) Tj ET\n", item.size, x, y));
        }
        y -= item.leading;
    }
    if !cur.is_empty() || pages.is_empty() {
        pages.push(cur);
    }

    // Add subtle page numbers at bottom right
    let total_pages = pages.len();
    for (idx, content) in pages.iter_mut().enumerate() {
        let footer = format!("Page {} of {}", idx + 1, total_pages);
        content.push_str(&format!(
            "BT /F1 8.5 Tf 1 0 0 1 {:.1} 30.0 Tm ({}) Tj ET\n",
            PAGE_W - MARGIN_X - 55.0,
            escape_pdf_string(&footer)
        ));
    }

    // Assemble PDF objects:
    // 1 = Catalog, 2 = Pages, 3 = F1 Helvetica, 4 = F2 Helvetica-Bold, then per page: (PageObj, ContentObj)
    let mut objects: Vec<Vec<u8>> = Vec::new();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());

    let mut kids = String::new();
    for i in 0..pages.len() {
        let page_obj_id = 5 + i * 2;
        kids.push_str(&format!("{page_obj_id} 0 R "));
    }
    objects.push(format!("<< /Type /Pages /Kids [ {kids}] /Count {} >>", pages.len()).into_bytes());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".to_vec());

    for (i, stream_text) in pages.iter().enumerate() {
        let content_obj_id = 6 + i * 2;
        let page_dict = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W:.0} {PAGE_H:.0}] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {content_obj_id} 0 R >>"
        );
        objects.push(page_dict.into_bytes());
        let stream_bytes = stream_text.as_bytes();
        let mut content_obj = format!("<< /Length {} >>\nstream\n", stream_bytes.len()).into_bytes();
        content_obj.extend_from_slice(stream_bytes);
        content_obj.extend_from_slice(b"endstream");
        objects.push(content_obj);
    }

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len() + 1);
    offsets.push(0);
    for (idx, obj) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        pdf.extend_from_slice(obj);
        pdf.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

// ── Pure-Rust DOCX (OOXML + ZIP Store) generator ────────────────────────────

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn docx_paragraph(text: &str, bold: bool, half_pts: u32, space_after: u32) -> String {
    let b_tag = if bold { "<w:b/>" } else { "" };
    format!(
        "<w:p><w:pPr><w:spacing w:after=\"{space_after}\"/></w:pPr><w:r><w:rPr>{b_tag}<w:sz w:val=\"{half_pts}\"/><w:szCs w:val=\"{half_pts}\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
        xml_escape(text)
    )
}

/// Builds a valid `.docx` (OOXML ZIP Store) document from Markdown content.
pub fn build_docx_document(title: &str, markdown: &str) -> Vec<u8> {
    let mut body = String::new();
    body.push_str(&docx_paragraph(&strip_inline_md(title), true, 36, 200));

    for raw in markdown.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            body.push_str(&docx_paragraph(&strip_inline_md(h), true, 24, 100));
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            body.push_str(&docx_paragraph(&strip_inline_md(h), true, 28, 120));
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            let clean = strip_inline_md(h);
            if !clean.eq_ignore_ascii_case(title.trim()) {
                body.push_str(&docx_paragraph(&clean, true, 32, 160));
            }
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            body.push_str(&docx_paragraph(&format!("• {}", strip_inline_md(item)), false, 22, 80));
        } else {
            body.push_str(&docx_paragraph(&strip_inline_md(trimmed), false, 22, 120));
        }
    }

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:body>{body}<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body>\
         </w:document>"
    );

    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
        <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
        <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
        <Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
        </Types>";

    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
        </Relationships>";

    let doc_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"/>";

    build_zip_store(&[
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/document.xml", document_xml.as_bytes()),
    ])
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn build_zip_store(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = data.len() as u32;
        let local_offset = out.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: store
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method: store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory
    let count = entries.len() as u16;
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

// ── Clean Print-Ready HTML generator ────────────────────────────────────────

pub fn build_html_document(title: &str, content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.to_ascii_lowercase().contains("<html") {
        return content.to_string();
    }
    let mut body = String::new();
    let mut in_list = false;
    for raw in content.lines() {
        let t = raw.trim();
        if t.is_empty() {
            if in_list {
                body.push_str("</ul>\n");
                in_list = false;
            }
            continue;
        }
        if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            if !in_list {
                body.push_str("<ul>\n");
                in_list = true;
            }
            body.push_str(&format!("  <li>{}</li>\n", xml_escape(&strip_inline_md(item))));
            continue;
        }
        if in_list {
            body.push_str("</ul>\n");
            in_list = false;
        }
        if let Some(h) = t.strip_prefix("### ") {
            body.push_str(&format!("<h3>{}</h3>\n", xml_escape(&strip_inline_md(h))));
        } else if let Some(h) = t.strip_prefix("## ") {
            body.push_str(&format!("<h2>{}</h2>\n", xml_escape(&strip_inline_md(h))));
        } else if let Some(h) = t.strip_prefix("# ") {
            body.push_str(&format!("<h1>{}</h1>\n", xml_escape(&strip_inline_md(h))));
        } else {
            body.push_str(&format!("<p>{}</p>\n", xml_escape(&strip_inline_md(t))));
        }
    }
    if in_list {
        body.push_str("</ul>\n");
    }
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\"/>\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"/>\n<title>{}</title>\n<style>\n@page {{ margin: 18mm; }}\nbody {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; color: #111827; max-width: 780px; margin: 32px auto; padding: 0 20px; line-height: 1.65; }}\nh1 {{ font-size: 1.85rem; margin-bottom: 0.5rem; border-bottom: 1px solid #e5e7eb; padding-bottom: 0.5rem; }}\nh2 {{ font-size: 1.3rem; margin-top: 1.6rem; }}\nh3 {{ font-size: 1.05rem; margin-top: 1.2rem; }}\np, li {{ font-size: 0.98rem; }}\nul {{ padding-left: 1.3rem; }}\n</style>\n</head>\n<body>\n<h1>{}</h1>\n{body}</body>\n</html>\n",
        xml_escape(title),
        xml_escape(title)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_document_has_valid_header_and_trailer() {
        let bytes = build_pdf_document("Q4 Report", "## Summary\n- Revenue grew 42%\n- Churn fell\n\nDetailed notes here.");
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Type /Catalog"));
        assert!(text.contains("Q4 Report"));
        assert!(text.contains("Revenue grew 42%"));
        assert!(text.contains("%%EOF"));
    }

    #[test]
    fn docx_document_is_valid_zip_with_ooxml_entries() {
        let bytes = build_docx_document("Project Brief", "## Goals\n- Ship eay_media\n- Zero deps");
        assert!(bytes.starts_with(b"PK\x03\x04"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("[Content_Types].xml"));
        assert!(text.contains("word/document.xml"));
        assert!(text.contains("Project Brief"));
        assert!(text.contains("Ship eay_media"));
    }

    #[test]
    fn html_document_wraps_markdown() {
        let html = build_html_document("Invoice", "## Items\n- Plan Pro");
        assert!(html.contains("<!doctype html>"));
        assert!(html.contains("<h1>Invoice</h1>"));
        assert!(html.contains("<li>Plan Pro</li>"));
    }

    #[test]
    fn rejects_path_traversal_filenames() {
        assert!(!is_safe_filename("../secret.txt"));
        assert!(!is_safe_filename("a/b.png"));
        assert!(!is_safe_filename(".hidden"));
        assert!(!is_safe_filename(""));
        assert!(is_safe_filename("report-1234abcd.pdf"));
    }
}
