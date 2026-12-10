use crate::store::McpServerRecord;
use reqwest::Client;
use serde_json::{json, Value};

mod transport;
#[cfg(test)]
use transport::expand_home;
use transport::rpc;
pub use transport::shutdown_server;

/// OpenAI and Anthropic reject tool names longer than this or outside `[A-Za-z0-9_-]`.
const MAX_TOOL_NAME: usize = 64;

/// Encodes an external MCP tool as `mcp__<server>__<tool>` so multiple servers never collide.
/// Names that would be too long or contain other characters are shortened to a stable
/// `mcp__<server>__<tool-prefix>_<hash>`; resolve those with [`McpToolIndex`], not [`parse_tool_name`].
pub fn encode_tool_name(server: &str, tool: &str) -> String {
    let full = format!("mcp__{server}__{tool}");
    let valid = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if full.len() <= MAX_TOOL_NAME && valid(&full) {
        return full;
    }
    use sha2::Digest;
    let hash: String = sha2::Sha256::digest(full.as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect();
    let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect::<String>();
    let head = format!("mcp__{}__{}", clean(server), clean(tool));
    // 9 = "_" + 8 hex chars
    format!("{}_{hash}", head.chars().take(MAX_TOOL_NAME - 9).collect::<String>())
}

/// One MCP tool as the gateway knows it.
#[derive(Debug, Clone)]
pub struct McpToolRef {
    pub server: String,
    pub tool: String,
    /// The server marked it `readOnlyHint` (it does not change anything).
    pub read_only: bool,
}

/// Maps tool names as shown to the model back to `(server, tool)`, including shortened ones.
#[derive(Debug, Default, Clone)]
pub struct McpToolIndex(std::collections::HashMap<String, McpToolRef>);

impl McpToolIndex {
    pub fn insert(&mut self, server: &str, tool: &str) -> String {
        self.insert_with(server, tool, false)
    }

    pub fn insert_with(&mut self, server: &str, tool: &str, read_only: bool) -> String {
        let name = encode_tool_name(server, tool);
        self.0.insert(name.clone(), McpToolRef { server: server.to_string(), tool: tool.to_string(), read_only });
        name
    }

    pub fn resolve(&self, shown: &str) -> Option<(&str, &str)> {
        self.0.get(shown).map(|r| (r.server.as_str(), r.tool.as_str()))
    }

    pub fn get(&self, shown: &str) -> Option<&McpToolRef> {
        self.0.get(shown)
    }

    pub fn extend(&mut self, other: McpToolIndex) {
        self.0.extend(other.0);
    }
}

/// Which gateway-run MCP tools an agent or key may use. Client-side tools (Claude Code, Codex,
/// Cursor) are never affected: their permission modes stay with the client.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ToolPolicy {
    /// `read_only` keeps only tools the server marks `readOnlyHint`; `none` offers no MCP tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// If set, only these tools (`server/tool`, `server/*` or `tool`) are offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    /// These tools are never offered (same patterns as `allow`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    /// `auto` (default) runs tools at once; `manual` waits for a person to approve each call;
    /// `manual_for_writes` approves only tools the server does not mark read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    /// Lets the model start subagents with the gateway's `delegate` tool, up to this many per
    /// request (and never deeper than three levels). 0 or unset turns it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_subagents: Option<u32>,
}

impl ToolPolicy {
    /// Checks a `mode` value from an API request.
    pub fn validate(&self) -> Result<(), String> {
        match self.mode.as_deref() {
            None | Some("all" | "read_only" | "none") => {}
            Some(other) => return Err(format!("unknown tool mode '{other}'; use all, read_only or none")),
        }
        match self.approval.as_deref() {
            None | Some("auto" | "manual" | "manual_for_writes") => Ok(()),
            Some(other) => Err(format!("unknown approval '{other}'; use auto, manual or manual_for_writes")),
        }
    }

    /// Whether running this tool must wait for a person.
    pub fn needs_approval(&self, read_only: bool) -> bool {
        match self.approval.as_deref() {
            Some("manual") => true,
            Some("manual_for_writes") => !read_only,
            _ => false,
        }
    }

    fn glob_match(pat: &str, text: &str) -> bool {
        if pat == "*" {
            return true;
        }
        if !pat.contains('*') {
            return pat == text;
        }
        let parts: Vec<&str> = pat.split('*').collect();
        let mut pos = 0usize;
        for (i, part) in parts.iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            if i == 0 {
                if !text.starts_with(part) {
                    return false;
                }
                pos = part.len();
            } else if i == parts.len() - 1 {
                if !text[pos..].ends_with(part) {
                    return false;
                }
                pos = text.len();
            } else if let Some(idx) = text[pos..].find(part) {
                pos += idx + part.len();
            } else {
                return false;
            }
        }
        true
    }

    fn matches(pattern: &str, t: &McpToolRef) -> bool {
        let pat = pattern.trim();
        match pat.split_once('/') {
            Some((srv, tool)) => Self::glob_match(srv, &t.server) && Self::glob_match(tool, &t.tool),
            None => Self::glob_match(pat, &t.tool),
        }
    }

    pub fn permits(&self, t: &McpToolRef) -> bool {
        let mode_ok = match self.mode.as_deref() {
            Some("none") => false,
            Some("read_only") => t.read_only,
            _ => true,
        };
        mode_ok
            && self.allow.as_ref().is_none_or(|a| a.iter().any(|p| Self::matches(p, t)))
            && !self.deny.iter().any(|p| Self::matches(p, t))
    }

    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// True only if every policy permits the tool, so combining an agent's and a key's policy keeps
/// the stricter of the two.
pub fn all_permit(policies: &[&ToolPolicy], t: &McpToolRef) -> bool {
    policies.iter().all(|p| p.permits(t))
}

/// Approval is needed if any policy asks for it.
pub fn any_needs_approval(policies: &[&ToolPolicy], read_only: bool) -> bool {
    policies.iter().any(|p| p.needs_approval(read_only))
}

/// Subagents the model may start: the smallest limit any policy sets, 0 if any turns it off
/// explicitly or none turns it on.
pub fn subagent_budget(policies: &[&ToolPolicy]) -> u32 {
    let set: Vec<u32> = policies.iter().filter_map(|p| p.max_subagents).collect();
    set.iter().copied().min().unwrap_or(0)
}

/// Splits `mcp__<server>__<tool>` back into `(server, tool)`.
pub fn parse_tool_name(full_name: &str) -> Option<(&str, &str)> {
    let rest = full_name.strip_prefix("mcp__")?;
    rest.split_once("__")
}

/// Fetches tools from an external MCP server and formats them as OpenAI `tools[]` definitions.
pub async fn list_tools_openai(http: &Client, server: &McpServerRecord) -> Result<Vec<Value>, String> {
    list_tools_indexed(http, server).await.map(|(tools, _)| tools)
}

/// Like [`list_tools_openai`], plus the index that maps each shown name back to the real tool.
pub async fn list_tools_indexed(http: &Client, server: &McpServerRecord) -> Result<(Vec<Value>, McpToolIndex), String> {
    let res = rpc(http, server, "tools/list", json!({})).await?;
    let mut index = McpToolIndex::default();
    let tools = res["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let name = t["name"].as_str()?;
            let schema =
                if t["inputSchema"].is_object() { t["inputSchema"].clone() } else { json!({ "type": "object", "properties": {} }) };
            let read_only = t["annotations"]["readOnlyHint"].as_bool().unwrap_or(false);
            Some(json!({
                "type": "function",
                "function": {
                    "name": index.insert_with(&server.name, name, read_only),
                    "description": t["description"].as_str().unwrap_or(""),
                    "parameters": schema,
                }
            }))
        })
        .collect();
    Ok((tools, index))
}

/// A tool's result: its text, plus any images as `data:` URLs the model can look at.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ToolOutput {
    pub text: String,
    pub images: Vec<String>,
}

/// Executes a tool on an external MCP server and returns its text output (images described in text).
pub async fn call_tool(http: &Client, server: &McpServerRecord, tool_name: &str, arguments: Value) -> Result<String, String> {
    call_tool_rich(http, server, tool_name, arguments).await.map(|o| o.text)
}

/// Like [`call_tool`], but keeps image results as images instead of dumping base64 into the text.
pub async fn call_tool_rich(http: &Client, server: &McpServerRecord, tool_name: &str, arguments: Value) -> Result<ToolOutput, String> {
    let res = rpc(http, server, "tools/call", json!({ "name": tool_name, "arguments": arguments })).await?;
    let out = tool_output(&res);
    if res["isError"].as_bool() == Some(true) {
        Err(out.text)
    } else {
        Ok(out)
    }
}

/// Splits MCP `content[]` into text and images; audio and binary resources become short notes.
fn tool_output(res: &Value) -> ToolOutput {
    let mut out = ToolOutput::default();
    let mut parts: Vec<String> = Vec::new();
    for item in res["content"].as_array().into_iter().flatten() {
        match item["type"].as_str().unwrap_or("") {
            "image" => match (item["data"].as_str(), item["mimeType"].as_str()) {
                (Some(data), Some(mime)) => {
                    out.images.push(format!("data:{mime};base64,{data}"));
                    parts.push(format!("[image {} attached]", out.images.len()));
                }
                _ => parts.push("[image without data]".into()),
            },
            "audio" => parts.push(format!("[audio {} omitted]", item["mimeType"].as_str().unwrap_or("?"))),
            "resource" => {
                let r = &item["resource"];
                match r["text"].as_str() {
                    Some(t) => parts.push(t.to_string()),
                    None => parts.push(format!(
                        "[resource {} ({})]",
                        r["uri"].as_str().unwrap_or("?"),
                        r["mimeType"].as_str().unwrap_or("binary")
                    )),
                }
            }
            "resource_link" => parts.push(format!("[resource {}]", item["uri"].as_str().unwrap_or("?"))),
            _ => match item["text"].as_str() {
                Some(t) => parts.push(t.to_string()),
                None => parts.push(item.to_string()),
            },
        }
    }
    out.text = if parts.is_empty() {
        res.get("structuredContent").map(Value::to_string).unwrap_or_else(|| res.to_string())
    } else {
        parts.join("\n")
    };
    out
}

/// One server parsed from a client config file (Claude Desktop, Cursor, Claude Code, VS Code).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct McpImport {
    pub name: String,
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: std::collections::HashMap<String, String>,
    pub url: Option<String>,
    pub headers: std::collections::HashMap<String, String>,
}

/// Reads `{"mcpServers": {...}}` (Claude/Cursor), `{"servers": {...}}` (VS Code) or a bare map.
/// Names are sanitized to the store's `[A-Za-z0-9_-]` rule; entries without command or url are skipped.
pub fn parse_client_config(cfg: &Value) -> Vec<McpImport> {
    let servers = cfg.get("mcpServers").or_else(|| cfg.get("servers")).unwrap_or(cfg);
    let str_map = |v: &Value| -> std::collections::HashMap<String, String> {
        v.as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default()
    };
    let Some(obj) = servers.as_object() else { return Vec::new() };
    obj.iter()
        .filter_map(|(name, s)| {
            let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
            let url = s.get("url").or_else(|| s.get("serverUrl")).and_then(Value::as_str).map(String::from);
            let command = s.get("command").and_then(Value::as_str).map(String::from);
            if url.is_none() && command.is_none() {
                return None;
            }
            Some(McpImport {
                name,
                transport: if url.is_some() { "http" } else { "stdio" }.into(),
                args: s["args"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                env: str_map(&s["env"]),
                headers: str_map(&s["headers"]),
                command: if url.is_some() { None } else { command },
                url,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
