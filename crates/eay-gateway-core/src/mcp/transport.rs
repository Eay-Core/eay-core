use crate::store::McpServerRecord;
use reqwest::Client;
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// `Command` does not go through a shell, so `~/Desktop` would reach the server literally.
pub(super) fn expand_home(s: &str) -> String {
    let home = || std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).ok();
    match (s.strip_prefix("~/"), s == "~") {
        (Some(rest), _) => home().map(|h| format!("{h}/{rest}")).unwrap_or_else(|| s.into()),
        (None, true) => home().unwrap_or_else(|| s.into()),
        _ => s.into(),
    }
}

/// One live stdio MCP server process, reused across calls so stateful servers (browsers, DB
/// sessions) keep their state and nothing pays a cold start per tool call.
struct StdioConn {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    reader: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next_id: i64,
    last_used: std::time::Instant,
    /// Last lines the server wrote to stderr, shown when it fails (missing npm package, bad token, …).
    stderr_tail: std::sync::Arc<parking_lot::Mutex<std::collections::VecDeque<String>>>,
}

/// Why a call failed: `Dead` means the process or pipe is gone, so a fresh spawn may succeed.
enum CallErr {
    Dead(String),
    Other(String),
}

type Slot = std::sync::Arc<tokio::sync::Mutex<Option<StdioConn>>>;

/// Live servers keyed by `name@updated_at`, so editing a server starts a new process.
fn pool() -> &'static parking_lot::Mutex<std::collections::HashMap<String, Slot>> {
    static POOL: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<String, Slot>>> = std::sync::OnceLock::new();
    POOL.get_or_init(Default::default)
}

const IDLE_TTL: Duration = Duration::from_secs(600);

impl StdioConn {
    async fn spawn(server: &McpServerRecord) -> Result<Self, String> {
        let cmd = server.command.as_deref().filter(|s| !s.trim().is_empty()).ok_or("MCP stdio server missing command")?;
        let mut child = Command::new(expand_home(cmd.trim()))
            .args(server.args.iter().map(|a| expand_home(a)))
            .envs(&server.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Failed to spawn MCP '{}': {e}", server.name))?;
        let stdin = child.stdin.take().ok_or("MCP stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("MCP stdout unavailable")?;
        // Drain stderr so a chatty server never blocks on a full pipe; keep the tail for error messages.
        let stderr_tail: std::sync::Arc<parking_lot::Mutex<std::collections::VecDeque<String>>> = Default::default();
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            let name = server.name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!("[mcp:{name}] {line}");
                    let mut t = tail.lock();
                    if t.len() >= 20 {
                        t.pop_front();
                    }
                    t.push_back(line.chars().take(400).collect());
                }
            });
        }
        let mut conn =
            Self { child, stdin, reader: BufReader::new(stdout).lines(), next_id: 1, last_used: std::time::Instant::now(), stderr_tail };
        let init = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "eay-gateway", "version": env!("CARGO_PKG_VERSION") }
        });
        if let Err(CallErr::Dead(m) | CallErr::Other(m)) = conn.request("initialize", init, Duration::from_secs(15)).await {
            return Err(format!("MCP '{}' initialize failed: {m}{}", server.name, conn.stderr_note().await));
        }
        conn.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await.map_err(|e| match e {
            CallErr::Dead(m) | CallErr::Other(m) => m,
        })?;
        Ok(conn)
    }

    /// ` (stderr: …)` with the server's last stderr lines, or empty. Waits briefly so a crashing
    /// process has time to print why.
    async fn stderr_note(&self) -> String {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let t = self.stderr_tail.lock();
        let lines: Vec<&str> = t.iter().rev().take(5).map(String::as_str).collect::<Vec<_>>().into_iter().rev().collect();
        if lines.is_empty() {
            String::new()
        } else {
            format!(" (stderr: {})", lines.join(" | "))
        }
    }

    async fn send(&mut self, msg: Value) -> Result<(), CallErr> {
        let mut line = serde_json::to_string(&msg).map_err(|e| CallErr::Other(e.to_string()))?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.map_err(|e| CallErr::Dead(format!("MCP write failed: {e}")))?;
        self.stdin.flush().await.map_err(|e| CallErr::Dead(format!("MCP flush failed: {e}")))
    }

    async fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, CallErr> {
        let id = self.next_id;
        self.next_id += 1;
        self.last_used = std::time::Instant::now();
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await?;
        let read = async {
            loop {
                let line = match self.reader.next_line().await {
                    Ok(Some(l)) => l,
                    Ok(None) => return Err(CallErr::Dead("MCP server closed stdout before replying".into())),
                    Err(e) => return Err(CallErr::Dead(format!("MCP read failed: {e}"))),
                };
                let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
                if v.get("id").and_then(Value::as_i64) != Some(id) {
                    continue; // notifications, logs, or server-initiated requests
                }
                if let Some(err) = v.get("error") {
                    return Err(CallErr::Other(err["message"].as_str().map(String::from).unwrap_or_else(|| err.to_string())));
                }
                return Ok(v["result"].clone());
            }
        };
        // A timed-out request leaves an unread reply on the pipe; treat the connection as unusable.
        tokio::time::timeout(timeout, read).await.map_err(|_| CallErr::Dead(format!("{method} timed out after {}s", timeout.as_secs())))?
    }
}

/// Kills idle processes and ones whose server record changed since they started.
fn sweep(current_key: &str, name: &str) {
    let mut pool = pool().lock();
    pool.retain(|k, slot| {
        let stale_version = k != current_key && k.split_once('@').map(|(n, _)| n) == Some(name);
        let idle = slot.try_lock().map(|g| g.as_ref().is_none_or(|c| c.last_used.elapsed() > IDLE_TTL)).unwrap_or(false);
        !(stale_version || idle && k != current_key)
    });
}

/// Stops every live process of a server; call after it is deleted, disabled or edited.
pub fn shutdown_server(name: &str) {
    let other = |k: &String| k.split_once('@').map(|(n, _)| n) != Some(name);
    pool().lock().retain(|k, _| other(k));
    http_sessions().lock().retain(|k, _| other(k));
}

async fn stdio_rpc(server: &McpServerRecord, method: &str, params: Value) -> Result<Value, String> {
    let key = format!("{}@{}", server.name, server.updated_at);
    sweep(&key, &server.name);
    let slot = pool().lock().entry(key).or_default().clone();
    let mut guard = slot.lock().await; // one call at a time per server; stdio MCP is a single pipe
                                       // Tool calls can run builds or browsers; listing should be quick.
    let timeout = if method == "tools/call" { Duration::from_secs(120) } else { Duration::from_secs(20) };
    for attempt in 0..2 {
        let reused = guard.as_ref().is_some_and(|c| c.last_used.elapsed() < IDLE_TTL);
        if !reused {
            *guard = Some(StdioConn::spawn(server).await?);
        }
        let Some(conn) = guard.as_mut() else { break };
        match conn.request(method, params.clone(), timeout).await {
            Ok(v) => return Ok(v),
            Err(CallErr::Other(m)) => return Err(m),
            Err(CallErr::Dead(m)) => {
                let note = match guard.take() {
                    Some(mut c) => {
                        let note = c.stderr_note().await;
                        let _ = c.child.kill().await;
                        note
                    }
                    None => String::new(),
                };
                // Only a reused process may have died between calls; a fresh one failing is a real error.
                if !reused || attempt == 1 {
                    return Err(format!("MCP '{}' {m}{note}", server.name));
                }
            }
        }
    }
    Err(format!("MCP '{}' is unavailable", server.name))
}

fn apply_http_headers(mut req: reqwest::RequestBuilder, server: &McpServerRecord, session_id: Option<&str>) -> reqwest::RequestBuilder {
    req = req.header("Accept", "application/json, text/event-stream");
    for (k, v) in &server.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(sid) = session_id {
        req = req.header("mcp-session-id", sid);
    }
    req
}

/// `mcp-session-id` per HTTP server (`name@updated_at`); `None` = initialized, server is stateless.
fn http_sessions() -> &'static parking_lot::Mutex<std::collections::HashMap<String, Option<String>>> {
    static S: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<String, Option<String>>>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

/// Parses a JSON-RPC reply that arrived as plain JSON or as an SSE body.
fn parse_rpc_body(body: &str) -> Result<Value, String> {
    if body.trim_start().starts_with("data:") || body.contains("\ndata:") || body.contains("\nevent:") || body.starts_with("event:") {
        body.lines()
            .filter_map(|l| l.trim().strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
            .find(|v| v.get("result").is_some() || v.get("error").is_some())
            .ok_or_else(|| "MCP SSE response contained no JSON-RPC result".to_string())
    } else {
        serde_json::from_str(body).map_err(|e| format!("Invalid MCP JSON response: {e}"))
    }
}

/// Runs the Streamable HTTP handshake and returns the session id the server assigned, if any.
async fn http_initialize(http: &Client, url: &str, server: &McpServerRecord) -> Result<Option<String>, String> {
    let init_req = json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "eay-gateway", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    let resp = apply_http_headers(http.post(url), server, None)
        .json(&init_req)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("MCP '{}' HTTP error: {e}", server.name))?;
    // Some servers skip the handshake entirely; treat a refusal as "no session" and let the call decide.
    if !resp.status().is_success() {
        return Ok(None);
    }
    let sid = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(String::from);
    let inited = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let _ = apply_http_headers(http.post(url), server, sid.as_deref()).json(&inited).timeout(Duration::from_secs(10)).send().await;
    Ok(sid)
}

async fn http_rpc(http: &Client, server: &McpServerRecord, method: &str, params: Value) -> Result<Value, String> {
    let url = server.url.as_deref().filter(|s| !s.trim().is_empty()).ok_or("MCP http server missing url")?;
    let key = format!("{}@{}", server.name, server.updated_at);
    let timeout = if method == "tools/call" { Duration::from_secs(120) } else { Duration::from_secs(20) };
    for attempt in 0..2 {
        let cached = http_sessions().lock().get(&key).cloned();
        let session_id = match cached {
            Some(sid) => sid,
            None => {
                let sid = http_initialize(http, url, server).await?;
                http_sessions().lock().insert(key.clone(), sid.clone());
                sid
            }
        };
        let req = json!({ "jsonrpc": "2.0", "id": rand::random::<u32>(), "method": method, "params": params });
        let resp = apply_http_headers(http.post(url), server, session_id.as_deref())
            .json(&req)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| format!("MCP '{}' HTTP error: {e}", server.name))?;
        let st = resp.status();
        // 404 on a session means it expired server-side: start a new one once.
        if st == reqwest::StatusCode::NOT_FOUND && session_id.is_some() && attempt == 0 {
            http_sessions().lock().remove(&key);
            continue;
        }
        if !st.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("MCP '{}' HTTP {st}: {}", server.name, txt.chars().take(500).collect::<String>()));
        }
        let body = resp.text().await.map_err(|e| e.to_string())?;
        let parsed = parse_rpc_body(&body)?;
        if let Some(err) = parsed.get("error") {
            return Err(err["message"].as_str().map(String::from).unwrap_or_else(|| err.to_string()));
        }
        return Ok(parsed["result"].clone());
    }
    Err(format!("MCP '{}' session could not be re-established", server.name))
}

pub(super) async fn rpc(http: &Client, server: &McpServerRecord, method: &str, params: Value) -> Result<Value, String> {
    if server.transport == "http" {
        http_rpc(http, server, method, params).await
    } else {
        stdio_rpc(server, method, params).await
    }
}
