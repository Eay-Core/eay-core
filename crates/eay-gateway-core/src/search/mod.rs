//! Web search (`/v1/search`) and page fetch (`/v1/fetch`) over the connected search providers,
//! normalized to one result shape, with failover across providers.

use crate::engine::{ChatError, GatewayEngine};
use serde::Deserialize;
use serde_json::{json, Value};

mod backends;
mod fallback;
mod fetch;
pub use backends::*;
use fallback::*;
pub use fetch::*;

const SEARCH_PROVIDERS: &[&str] = &[
    "tavily",
    "exa",
    "brave-search",
    "serper",
    "searchapi",
    "google-pse",
    "linkup",
    "youcom",
    "searxng",
    "tinyfish",
    "ollama-search",
    "xquik",
];
const FETCH_PROVIDERS: &[&str] = &["jina-reader", "firecrawl", "tavily", "exa", "tinyfish"];

#[derive(Debug, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    /// Provider id or alias; omitted = every connected search provider in turn.
    pub provider: Option<String>,
    pub max_results: Option<u32>,
    /// "web" (default) or "news".
    pub search_type: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FetchRequest {
    pub url: String,
    pub provider: Option<String>,
    /// "markdown" (default), "text" or "html".
    pub format: Option<String>,
}

pub async fn web_search(engine: &GatewayEngine, req: SearchRequest) -> Result<Value, ChatError> {
    let q = req.query.trim();
    if q.is_empty() {
        return Err(ChatError::BadRequest("query is required".into()));
    }
    let n = req.max_results.unwrap_or(5).clamp(1, 20);
    let news = req.search_type.as_deref() == Some("news");
    match candidates(engine, SEARCH_PROVIDERS, req.provider.as_deref()) {
        Ok(cands) => {
            let (p, results) = first_ok(
                engine,
                cands,
                |c, p, key, base| search_request(c, p.id, key, base, q, n, news),
                |p, body| serde_json::from_str::<Value>(body).ok().map(|v| normalize_search(p.id, &v, news, n as usize)),
            )
            .await?;
            Ok(json!({ "provider": p.id, "query": q, "results": results }))
        }
        Err(_) if req.provider.as_deref().map(str::trim).unwrap_or("").is_empty() => {
            let (prov, results) = zero_key_search_fallback(&engine.http_client, q, n as usize, news).await?;
            Ok(json!({ "provider": prov, "query": q, "results": results }))
        }
        Err(e) => Err(e),
    }
}

pub const WEB_SERVER: &str = "eay_web";

/// Deep research must read (fetch) at least this many pages before its final answer.
pub const DEEP_MIN_SOURCES: usize = 3;

/// System prompt for `x-eay-web-search: deep`.
pub fn deep_research_prompt(today: &str) -> String {
    format!(
        "[Deep Research Mode · Today is {today}]\n\
You are running a thorough research task with live web_search and web_fetch tools. Follow this protocol:\n\
1. Plan: break the question into 3-5 sub-questions or angles (definitions, latest status, numbers, opposing views, primary sources).\n\
2. Search broadly: run several distinct web_search queries (rephrase, use English and the user's language, add the year for recent topics; use search_type \"news\" for current events).\n\
3. Read sources: web_fetch at least {DEEP_MIN_SOURCES} of the most authoritative results (official docs, primary data, reputable outlets). Snippets alone are not evidence.\n\
4. Cross-check: when sources disagree or a number matters, find a second source. Prefer the newest data and note dates.\n\
5. Report in the user's language as Markdown: a short direct answer first, then findings by sub-question, then caveats/uncertainty, then a numbered **Sources** list. Cite inline as [n] linked to the source URL. Never invent sources or numbers."
    )
}

/// Sent back when the model tries to answer before reading enough sources.
pub fn deep_research_nudge(pages_read: usize) -> String {
    format!(
        "[System: Deep research is not done yet: you have read {pages_read} of at least {DEEP_MIN_SOURCES} sources in full. Continue the research: run more web_search queries if needed and web_fetch the most authoritative results, then write the cited report. If the tools cannot find more sources, say so explicitly in the report.]"
    )
}

/// Built-in `eay_web` agent tools (`web_search` and `web_fetch`) exposed when `x-eay-web-search: true`.
pub fn tools() -> (Vec<Value>, crate::mcp::McpToolIndex) {
    let mut index = crate::mcp::McpToolIndex::default();
    let search_name = index.insert_with(WEB_SERVER, "web_search", true);
    let fetch_name = index.insert_with(WEB_SERVER, "web_fetch", true);
    let defs = vec![
        json!({
            "type": "function",
            "function": {
                "name": search_name,
                "description": "Search the live web for up-to-date facts, documentation, news, or libraries. Returns ranked titles, URLs, and snippets.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Concise search query" },
                        "max_results": { "type": "integer", "description": "Number of results to return (default 6, max 15)" },
                        "search_type": { "type": "string", "enum": ["web", "news"], "description": "General web search (default) or recent news" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": fetch_name,
                "description": "Read the full content of a web page URL as clean Markdown. Use this to inspect promising search results, documentation pages, or user-provided links.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "Full http:// or https:// URL to read" }
                    },
                    "required": ["url"]
                }
            }
        }),
    ];
    (defs, index)
}

pub async fn call_tool(engine: &GatewayEngine, tool: &str, args: &Value) -> String {
    match tool {
        "web_search" => {
            let query = args["query"].as_str().unwrap_or("").to_string();
            let max_results = args["max_results"].as_u64().map(|n| n.clamp(1, 15) as u32).or(Some(6));
            let search_type = args["search_type"].as_str().map(String::from);
            match web_search(engine, SearchRequest { query, provider: None, max_results, search_type }).await {
                Ok(val) => {
                    let prov = val["provider"].as_str().unwrap_or("web");
                    let items = val["results"].as_array().cloned().unwrap_or_default();
                    if items.is_empty() {
                        return format!("No web search results found (via {prov}). Try a broader query.");
                    }
                    let mut out = format!("Web search results (via {prov}):\n\n");
                    for (idx, it) in items.iter().enumerate() {
                        let title = it["title"].as_str().unwrap_or("(untitled)");
                        let url = it["url"].as_str().unwrap_or("");
                        let snippet = it["snippet"].as_str().unwrap_or("");
                        out.push_str(&format!("{}. [{}]({})\n", idx + 1, title, url));
                        if !snippet.is_empty() {
                            out.push_str(&format!("   {}\n", snippet));
                        }
                    }
                    out
                }
                Err(e) => format!("Web search error: {}", e.message()),
            }
        }
        "web_fetch" => {
            let url = args["url"].as_str().unwrap_or("").to_string();
            match web_fetch(engine, FetchRequest { url: url.clone(), provider: None, format: Some("markdown".into()) }).await {
                Ok(val) => {
                    let title = val["title"].as_str().unwrap_or("");
                    let content = val["content"].as_str().unwrap_or("");
                    let clipped: String = content.chars().take(24_000).collect();
                    let suffix = if content.chars().count() > 24_000 { "\n\n… [content truncated at 24,000 chars]" } else { "" };
                    if title.is_empty() {
                        format!("Source: {url}\n\n{clipped}{suffix}")
                    } else {
                        format!("# {title}\nSource: {url}\n\n{clipped}{suffix}")
                    }
                }
                Err(e) => format!("Web fetch error for {url}: {}", e.message()),
            }
        }
        other => format!("Unknown web tool: {other}"),
    }
}

#[cfg(test)]
mod tests;
