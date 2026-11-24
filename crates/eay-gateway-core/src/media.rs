//! Adapters for TTS / STT / image providers whose APIs are not OpenAI-shaped. Each one takes the
//! OpenAI request the client sent to `/v1/audio/*` or `/v1/images/generations` and answers in the
//! OpenAI shape, so clients never see the difference.

use crate::engine::PassthroughPayload;
use base64::Engine as _;
use bytes::Bytes;
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::time::Duration;

/// Providers served here instead of by plain OpenAI forwarding.
pub const NATIVE: &[&str] = &[
    "elevenlabs",
    "cartesia",
    "playht",
    "fish-audio",
    "inworld",
    "deepgram",
    "coqui",
    "tortoise",
    "assemblyai",
    "black-forest-labs",
    "stability-ai",
    "fal-ai",
    "runwayml",
    "sdwebui",
    "nanobanana",
];

pub fn is_native(id: &str) -> bool {
    NATIVE.contains(&id)
}

type Reply = Result<(String, Bytes), String>;

const POLL_EVERY: Duration = Duration::from_millis(1500);
const POLL_FOR: Duration = Duration::from_secs(180);

/// Runs one request against a native-API provider. `path` is the OpenAI endpoint the client hit.
pub async fn call(c: &Client, id: &str, path: &str, key: &str, base: &str, model: &str, payload: &PassthroughPayload) -> Reply {
    match (path, payload) {
        ("audio/speech", PassthroughPayload::Json(b)) => speech(c, id, key, base, model, b).await,
        ("audio/transcriptions" | "audio/translations", PassthroughPayload::Raw { content_type, body }) => {
            let parts = multipart_parts(content_type, body);
            let file = parts.iter().find(|p| p.name == "file").ok_or("multipart body has no `file` field")?;
            let lang = parts.iter().find(|p| p.name == "language").map(|p| String::from_utf8_lossy(&p.data).trim().to_string());
            let text = transcribe(c, id, key, base, model, file, lang.filter(|l| !l.is_empty())).await?;
            Ok(("application/json".into(), Bytes::from(json!({ "text": text }).to_string())))
        }
        ("images/generations", PassthroughPayload::Json(b)) => {
            let data = image(c, id, key, base, model, b).await?;
            let out = json!({ "created": chrono::Utc::now().timestamp(), "data": data });
            Ok(("application/json".into(), Bytes::from(out.to_string())))
        }
        _ => Err(format!("{id} does not serve /v1/{path}")),
    }
}

async fn send(r: RequestBuilder, who: &str) -> Result<reqwest::Response, String> {
    let r = r.timeout(Duration::from_secs(120)).send().await.map_err(|e| format!("{who}: {e}"))?;
    if r.status().is_success() {
        return Ok(r);
    }
    let status = r.status();
    let body = r.text().await.unwrap_or_default();
    Err(format!("{who} HTTP {status}: {}", body.chars().take(300).collect::<String>()))
}

async fn send_json(r: RequestBuilder, who: &str) -> Result<Value, String> {
    send(r, who).await?.json::<Value>().await.map_err(|e| format!("{who}: {e}"))
}

async fn audio_reply(r: RequestBuilder, who: &str) -> Reply {
    let r = send(r, who).await?;
    let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("audio/mpeg").to_string();
    let b = r.bytes().await.map_err(|e| format!("{who}: {e}"))?;
    if b.is_empty() {
        return Err(format!("{who} returned empty audio"));
    }
    Ok((ct, b))
}

/// Polls `url` until `done` returns Some(Ok) or Some(Err).
async fn poll(
    c: &Client,
    who: &str,
    req: impl Fn(&Client) -> RequestBuilder,
    done: impl Fn(&Value) -> Option<Result<Value, String>>,
) -> Result<Value, String> {
    let deadline = std::time::Instant::now() + POLL_FOR;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(POLL_EVERY).await;
        let v = send_json(req(c), who).await?;
        if let Some(r) = done(&v) {
            return r;
        }
    }
    Err(format!("{who}: timed out waiting for the result"))
}

// ── Text to speech ───────────────────────────────────────────────────────

async fn speech(c: &Client, id: &str, key: &str, base: &str, model: &str, b: &Value) -> Reply {
    let text = b["input"].as_str().ok_or("`input` is required")?;
    let voice = b["voice"].as_str().filter(|v| !v.is_empty());
    match id {
        "elevenlabs" => {
            // `eleven_v3/<voice>` or model + OpenAI `voice` field.
            let (model_id, voice) = match model.split_once('/') {
                Some((m, v)) => (m, Some(v)),
                None => (model, voice),
            };
            let voice = voice.ok_or("ElevenLabs needs a voice id: set `voice` or use model `<model>/<voice-id>`")?;
            let fmt = match b["response_format"].as_str() {
                Some("opus") => "opus_48000_128",
                Some("wav") => "wav_24000",
                Some("pcm") => "pcm_24000",
                _ => "mp3_44100_128",
            };
            let r = c
                .post(format!("{base}/text-to-speech/{voice}"))
                .query(&[("output_format", fmt)])
                .header("xi-api-key", key)
                .json(&json!({ "text": text, "model_id": model_id }));
            audio_reply(r, id).await
        }
        "cartesia" => {
            let mut body = json!({
                "model_id": model, "transcript": text,
                "output_format": { "container": "mp3", "bit_rate": 128000, "sample_rate": 44100 }
            });
            if let Some(v) = voice {
                body["voice"] = json!({ "mode": "id", "id": v });
            }
            audio_reply(
                c.post(format!("{base}/tts/bytes")).header("X-API-Key", key).header("Cartesia-Version", "2024-06-10").json(&body),
                id,
            )
            .await
        }
        "playht" => {
            // PlayHT keys carry the user id: `<user-id>:<api-key>`.
            let (user, k) = key.split_once(':').ok_or("PlayHT key must be `<user-id>:<api-key>`")?;
            let r = c
                .post(format!("{base}/tts/stream"))
                .header("X-USER-ID", user)
                .bearer_auth(k)
                .header("Accept", "audio/mpeg")
                .json(&json!({ "text": text, "voice": voice.ok_or("PlayHT needs `voice` (a voice manifest URL)")?, "voice_engine": model, "output_format": "mp3" }));
            audio_reply(r, id).await
        }
        "fish-audio" => {
            let mut body = json!({ "text": text, "format": "mp3" });
            if let Some(v) = voice {
                body["reference_id"] = json!(v);
            }
            audio_reply(c.post(format!("{base}/tts")).bearer_auth(key).header("model", model).json(&body), id).await
        }
        "inworld" => {
            let body =
                json!({ "text": text, "voiceId": voice.unwrap_or("Alex"), "modelId": model, "audioConfig": { "audioEncoding": "MP3" } });
            let v =
                send_json(c.post(format!("{base}/tts/v1/voice")).header("Authorization", format!("Basic {key}")).json(&body), id).await?;
            let audio = v["audioContent"].as_str().ok_or("Inworld returned no audio")?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(audio).map_err(|e| e.to_string())?;
            Ok(("audio/mpeg".into(), Bytes::from(bytes)))
        }
        "deepgram" => {
            let r = c
                .post(format!("{base}/speak"))
                .query(&[("model", model)])
                .header("Authorization", format!("Token {key}"))
                .json(&json!({ "text": text }));
            audio_reply(r, id).await
        }
        "coqui" => {
            let mut body = json!({ "text": text });
            if let Some(v) = voice {
                body["speaker_id"] = json!(v);
            }
            audio_reply(c.post(format!("{base}/api/tts")).json(&body), id).await
        }
        "tortoise" => {
            audio_reply(c.post(format!("{base}/api/tts")).json(&json!({ "text": text, "voice": voice.unwrap_or("random") })), id).await
        }
        _ => Err(format!("{id} does not do text to speech")),
    }
}

// ── Speech to text ───────────────────────────────────────────────────────

async fn transcribe(c: &Client, id: &str, key: &str, base: &str, model: &str, file: &Part, lang: Option<String>) -> Result<String, String> {
    let audio_ct = file.content_type.clone().unwrap_or_else(|| "application/octet-stream".into());
    match id {
        "deepgram" => {
            let mut q = vec![("model", model.to_string()), ("smart_format", "true".into()), ("punctuate", "true".into())];
            match lang {
                Some(l) => q.push(("language", l)),
                None => q.push(("detect_language", "true".into())),
            }
            let r = c
                .post(format!("{base}/listen"))
                .query(&q)
                .header("Authorization", format!("Token {key}"))
                .header("content-type", audio_ct)
                .body(file.data.clone());
            let v = send_json(r, id).await?;
            Ok(v["results"]["channels"][0]["alternatives"][0]["transcript"].as_str().unwrap_or_default().to_string())
        }
        "assemblyai" => {
            let up = send_json(c.post(format!("{base}/v2/upload")).header("authorization", key).body(file.data.clone()), id).await?;
            let audio_url = up["upload_url"].as_str().ok_or("AssemblyAI upload returned no url")?;
            let mut body = json!({ "audio_url": audio_url, "speech_models": [model] });
            match lang {
                Some(l) => body["language_code"] = json!(l),
                None => body["language_detection"] = json!(true),
            }
            let sub = send_json(c.post(format!("{base}/v2/transcript")).header("authorization", key).json(&body), id).await?;
            let tid = sub["id"].as_str().ok_or("AssemblyAI returned no transcript id")?.to_string();
            let url = format!("{base}/v2/transcript/{tid}");
            let done = poll(
                c,
                id,
                |c| c.get(&url).header("authorization", key),
                |v| match v["status"].as_str() {
                    Some("completed") => Some(Ok(v.clone())),
                    Some("error") => Some(Err(v["error"].as_str().unwrap_or("AssemblyAI failed").to_string())),
                    _ => None,
                },
            )
            .await?;
            Ok(done["text"].as_str().unwrap_or_default().to_string())
        }
        "elevenlabs" => {
            let part = reqwest::multipart::Part::bytes(file.data.to_vec())
                .file_name(file.filename.clone().unwrap_or_else(|| "audio".into()))
                .mime_str(&audio_ct)
                .map_err(|e| e.to_string())?;
            let mut form = reqwest::multipart::Form::new().text("model_id", model.to_string()).part("file", part);
            if let Some(l) = lang {
                form = form.text("language_code", l);
            }
            let v = send_json(c.post(format!("{base}/speech-to-text")).header("xi-api-key", key).multipart(form), id).await?;
            Ok(v["text"].as_str().unwrap_or_default().to_string())
        }
        _ => Err(format!("{id} does not do speech to text")),
    }
}

// ── Images ───────────────────────────────────────────────────────────────

/// OpenAI `size` → aspect ratio, for providers that take a ratio.
fn ratio(size: Option<&str>) -> &'static str {
    match size {
        Some("1024x1792") => "9:16",
        Some("1792x1024") => "16:9",
        Some("1024x1536") => "2:3",
        Some("1536x1024") => "3:2",
        _ => "1:1",
    }
}

fn dims(size: Option<&str>) -> (u32, u32) {
    size.and_then(|s| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((1024, 1024))
}

fn urls(list: impl IntoIterator<Item = Option<String>>) -> Vec<Value> {
    list.into_iter().flatten().map(|u| json!({ "url": u })).collect()
}

async fn image(c: &Client, id: &str, key: &str, base: &str, model: &str, b: &Value) -> Result<Vec<Value>, String> {
    let prompt = b["prompt"].as_str().ok_or("`prompt` is required")?;
    let size = b["size"].as_str();
    let n = b["n"].as_u64().unwrap_or(1).clamp(1, 4);
    match id {
        "black-forest-labs" => {
            let (w, h) = dims(size);
            let sub = send_json(
                c.post(format!("{base}/{model}")).header("x-key", key).json(&json!({ "prompt": prompt, "width": w, "height": h })),
                id,
            )
            .await?;
            let url = sub["polling_url"].as_str().ok_or("BFL returned no polling_url")?.to_string();
            let done = poll(
                c,
                id,
                |c| c.get(&url).header("x-key", key),
                |v| match v["status"].as_str() {
                    Some("Ready") => Some(Ok(v.clone())),
                    Some("Error" | "Failed" | "Content Moderated" | "Request Moderated") => Some(Err(format!("BFL: {}", v["status"]))),
                    _ => None,
                },
            )
            .await?;
            Ok(urls([done["result"]["sample"].as_str().map(String::from)]))
        }
        "stability-ai" => {
            let endpoint = if model.contains("ultra") {
                "ultra"
            } else if model.starts_with("sd3") {
                "sd3"
            } else {
                "core"
            };
            let mut form = reqwest::multipart::Form::new()
                .text("prompt", prompt.to_string())
                .text("aspect_ratio", ratio(size))
                .text("output_format", "png");
            if endpoint == "sd3" {
                form = form.text("model", model.to_string());
            }
            let v =
                send_json(c.post(format!("{base}/{endpoint}")).bearer_auth(key).header("Accept", "application/json").multipart(form), id)
                    .await?;
            let img = v["image"].as_str().ok_or("Stability returned no image")?;
            Ok(vec![json!({ "b64_json": img })])
        }
        "fal-ai" => {
            let auth = format!("Key {key}");
            let sub = send_json(
                c.post(format!("{base}/{model}")).header("Authorization", &auth).json(&json!({ "prompt": prompt, "num_images": n })),
                id,
            )
            .await?;
            let status_url = sub["status_url"].as_str().ok_or("fal returned no status_url")?.to_string();
            let response_url = sub["response_url"].as_str().ok_or("fal returned no response_url")?.to_string();
            poll(
                c,
                id,
                |c| c.get(&status_url).header("Authorization", &auth),
                |v| match v["status"].as_str() {
                    Some("COMPLETED") => Some(Ok(Value::Null)),
                    Some("FAILED" | "ERROR") => Some(Err(format!("fal: {}", v["error"]))),
                    _ => None,
                },
            )
            .await?;
            let out = send_json(c.get(&response_url).header("Authorization", &auth), id).await?;
            let imgs = out["images"].as_array().cloned().unwrap_or_else(|| vec![out["image"].clone()]);
            Ok(urls(imgs.iter().map(|i| i["url"].as_str().or(i.as_str()).map(String::from))))
        }
        "runwayml" => {
            let sub = send_json(
                c.post(format!("{base}/text_to_image")).bearer_auth(key).header("X-Runway-Version", "2024-11-06").json(&json!({
                    "promptText": prompt, "model": model, "ratio": runway_ratio(size)
                })),
                id,
            )
            .await?;
            let tid = sub["id"].as_str().ok_or("Runway returned no task id")?.to_string();
            let url = format!("{base}/tasks/{tid}");
            let done = poll(
                c,
                id,
                |c| c.get(&url).bearer_auth(key).header("X-Runway-Version", "2024-11-06"),
                |v| match v["status"].as_str() {
                    Some("SUCCEEDED") => Some(Ok(v.clone())),
                    Some("FAILED" | "CANCELLED") => Some(Err(format!("Runway: {}", v["failure"]))),
                    _ => None,
                },
            )
            .await?;
            Ok(urls(done["output"].as_array().into_iter().flatten().map(|u| u.as_str().map(String::from))))
        }
        "sdwebui" => {
            let (w, h) = dims(size);
            let v = send_json(
                c.post(format!("{base}/sdapi/v1/txt2img"))
                    .json(&json!({ "prompt": prompt, "width": w, "height": h, "steps": 20, "batch_size": n })),
                id,
            )
            .await?;
            Ok(v["images"].as_array().into_iter().flatten().filter_map(|i| i.as_str()).map(|i| json!({ "b64_json": i })).collect())
        }
        "nanobanana" => {
            let body = json!({ "prompt": prompt, "type": "TEXTTOIAMGE", "numImages": n, "image_size": ratio(size), "callBackUrl": "https://localhost/callback" });
            let sub = send_json(c.post(format!("{base}/api/v1/nanobanana/generate")).bearer_auth(key).json(&body), id).await?;
            let tid = sub["data"]["taskId"].as_str().ok_or_else(|| format!("NanoBanana: {}", sub["msg"]))?.to_string();
            let url = format!("{base}/api/v1/nanobanana/record-info");
            let done = poll(
                c,
                id,
                |c| c.get(&url).query(&[("taskId", &tid)]).bearer_auth(key),
                |v| match v["data"]["successFlag"].as_i64() {
                    Some(1) => Some(Ok(v["data"].clone())),
                    Some(2 | 3) => Some(Err(format!("NanoBanana: {}", v["data"]["errorMessage"]))),
                    _ => None,
                },
            )
            .await?;
            let r = &done["response"];
            Ok(urls([r["resultImageUrl"].as_str().or(r["originImageUrl"].as_str()).map(String::from)]))
        }
        _ => Err(format!("{id} does not generate images")),
    }
}

/// Runway takes pixel ratios, not aspect names.
fn runway_ratio(size: Option<&str>) -> &'static str {
    match ratio(size) {
        "16:9" => "1920:1080",
        "9:16" => "1080:1920",
        _ => "1024:1024",
    }
}

// ── multipart/form-data reading ──────────────────────────────────────────

pub struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub data: Bytes,
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|i| i + from)
}

fn header_param(headers: &str, key: &str) -> Option<String> {
    let at = headers.find(&format!("{key}=\""))? + key.len() + 2;
    let end = headers[at..].find('"')?;
    Some(headers[at..at + end].to_string())
}

/// Splits a `multipart/form-data` body into its parts (binary-safe).
pub fn multipart_parts(content_type: &str, body: &Bytes) -> Vec<Part> {
    let Some(boundary) = content_type.split(';').find_map(|p| p.trim().strip_prefix("boundary=")) else { return Vec::new() };
    let delim = format!("--{}", boundary.trim_matches('"'));
    let delim = delim.as_bytes();
    let mut out = Vec::new();
    let mut pos = match find(body, delim, 0) {
        Some(p) => p + delim.len(),
        None => return out,
    };
    while let Some(next) = find(body, delim, pos) {
        let part = &body[pos..next];
        pos = next + delim.len();
        let part = part.strip_prefix(b"\r\n").unwrap_or(part);
        let Some(split) = find(part, b"\r\n\r\n", 0) else { continue };
        let headers = String::from_utf8_lossy(&part[..split]).to_string();
        let data = &part[split + 4..];
        let data = data.strip_suffix(b"\r\n").unwrap_or(data);
        let Some(name) = header_param(&headers, "name") else { continue };
        let content_type = headers.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case("content-type").then(|| v.trim().to_string())
        });
        out.push(Part { name, filename: header_param(&headers, "filename"), content_type, data: body.slice_ref(data) });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_native_provider_is_registered_as_media() {
        for id in NATIVE {
            let p = crate::providers::find_provider_by_id(id).unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(p.family, crate::providers::MEDIA, "{id}");
        }
    }

    #[test]
    fn reads_multipart_fields_and_binary_files() {
        let body = Bytes::from_static(
            b"--XyZ\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ndg/nova-3\r\n--XyZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n\x00\x01\r\n\x02\r\n--XyZ--\r\n",
        );
        let parts = multipart_parts("multipart/form-data; boundary=XyZ", &body);
        assert_eq!(parts.len(), 2);
        assert_eq!(&parts[0].data[..], b"dg/nova-3");
        assert_eq!(parts[1].filename.as_deref(), Some("a.wav"));
        assert_eq!(parts[1].content_type.as_deref(), Some("audio/wav"));
        assert_eq!(&parts[1].data[..], b"\x00\x01\r\n\x02");
    }

    #[test]
    fn maps_openai_sizes() {
        assert_eq!(ratio(Some("1792x1024")), "16:9");
        assert_eq!(ratio(None), "1:1");
        assert_eq!(dims(Some("512x768")), (512, 768));
        assert_eq!(runway_ratio(Some("1024x1792")), "1080:1920");
    }
}
