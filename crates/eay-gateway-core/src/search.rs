//! Web search (`/v1/search`) and page fetch (`/v1/fetch`) over the connected search providers,
//! normalized to one result shape, with failover across providers.

use crate::engine::{ChatError, GatewayEngine};
use crate::providers::{find_provider_by_alias, Provider, PROVIDERS, SEARCH};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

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

fn err(status: u16, message: String) -> ChatError {
    ChatError { status, body: json!({ "error": { "message": message, "type": "gateway_error" } }) }
}

/// Connected providers that support `ops`, as (provider, key, base). A named provider narrows it to that one.
fn candidates(engine: &GatewayEngine, ops: &[&str], wanted: Option<&str>) -> Result<Vec<(&'static Provider, String, String)>, ChatError> {
    let wanted = match wanted.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => {
            let p = find_provider_by_alias(w)
                .filter(|p| ops.contains(&p.id))
                .ok_or_else(|| err(400, format!("'{w}' does not support this")))?;
            Some(p.id)
        }
        None => None,
    };
    let out: Vec<_> = PROVIDERS
        .iter()
        .filter(|p| p.family == SEARCH && ops.contains(&p.id) && wanted.map(|w| w == p.id).unwrap_or(true))
        .filter_map(|p| {
            let rec = engine.store.get_provider_record(p.id);
            // Public HTTPS zero-key readers (like `jina-reader`) work out of the box unless explicitly paused.
            let is_public_zero_key = !p.needs_key && p.base_url.starts_with("https://");
            match &rec {
                Some(r) if !r.enabled => return None,
                None if !is_public_zero_key => return None,
                _ => {}
            }
            let key = engine.store.get_provider_key(p.id).unwrap_or_default();
            if p.needs_key && key.is_empty() {
                return None;
            }
            let base = rec.and_then(|r| r.base_url).filter(|b| !b.trim().is_empty()).unwrap_or_else(|| p.base_url.to_string());
            Some((p, key, base.trim_end_matches('/').to_string()))
        })
        .collect();
    if out.is_empty() {
        return Err(err(400, "No connected provider can serve this; connect one under Providers".into()));
    }
    Ok(out)
}

pub fn search_request(c: &reqwest::Client, id: &str, key: &str, base: &str, q: &str, n: u32, news: bool) -> reqwest::RequestBuilder {
    let n_s = n.to_string();
    match id {
        "tavily" => c.post(format!("{base}/search")).bearer_auth(key).json(&json!({
            "query": q, "max_results": n, "topic": if news { "news" } else { "general" }
        })),
        "exa" => {
            let mut b = json!({ "query": q, "numResults": n, "type": "auto", "highlights": true });
            if news {
                b["category"] = json!("news");
            }
            c.post(format!("{base}/search")).header("x-api-key", key).json(&b)
        }
        "brave-search" => c
            .get(format!("{base}/{}", if news { "news/search" } else { "web/search" }))
            .header("X-Subscription-Token", key)
            .query(&[("q", q), ("count", &n_s)]),
        "serper" => {
            c.post(format!("{base}/{}", if news { "news" } else { "search" })).header("X-API-Key", key).json(&json!({ "q": q, "num": n }))
        }
        "searchapi" => {
            c.get(format!("{base}/search")).query(&[("engine", if news { "google_news" } else { "google" }), ("q", q), ("api_key", key)])
        }
        // The `cx` engine id rides on the saved base URL (`…/customsearch/v1?cx=…`).
        "google-pse" => c.get(base).query(&[("key", key), ("q", q), ("num", &n.min(10).to_string())]),
        "linkup" => c.post(format!("{base}/search")).bearer_auth(key).json(&json!({
            "q": q, "depth": "standard", "outputType": "searchResults", "maxResults": n
        })),
        "youcom" => c.get(format!("{base}/search")).header("X-API-Key", key).query(&[("query", q), ("count", &n.min(100).to_string())]),
        "searxng" => {
            let url = if base.ends_with("/search") { base.to_string() } else { format!("{base}/search") };
            c.get(url).query(&[("q", q), ("format", "json"), ("categories", if news { "news" } else { "general" })])
        }
        "tinyfish" => {
            let mut r = c.get(base).header("X-API-Key", key).query(&[("query", q)]);
            if news {
                r = r.query(&[("domain_type", "news")]);
            }
            r
        }
        "ollama-search" => c.post(format!("{base}/web_search")).bearer_auth(key).json(&json!({ "query": q, "max_results": n })),
        "xquik" => c.get(format!("{base}/x/tweets/search")).header("x-api-key", key).query(&[("q", q), ("limit", &n_s)]),
        _ => unreachable!("not a search provider: {id}"),
    }
}

fn s(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(String::from)
}

/// Maps a provider's response to `[{title, url, snippet, published_at, score}]`.
pub fn normalize_search(id: &str, data: &Value, news: bool, n: usize) -> Vec<Value> {
    let section = if news { "news" } else { "web" };
    let items = match id {
        "serper" => &data[if news { "news" } else { "organic" }],
        "brave-search" => &data[section]["results"],
        "google-pse" => &data["items"],
        "searchapi" if data["organic_results"].is_array() => &data["organic_results"],
        "searchapi" => &data["top_stories"],
        "youcom" => &data["results"][section],
        "xquik" => &data["tweets"],
        _ => &data["results"],
    };
    items
        .as_array()
        .into_iter()
        .flatten()
        .take(n)
        .map(|it| {
            let (title, url) = if id == "xquik" {
                let user = it["author"]["username"].as_str().unwrap_or("");
                let tid = it["id"].as_str().map(String::from).unwrap_or_else(|| it["id"].to_string());
                let url = if user.is_empty() {
                    format!("https://x.com/i/web/status/{tid}")
                } else {
                    format!("https://x.com/{user}/status/{tid}")
                };
                (if user.is_empty() { "X post".to_string() } else { format!("@{user} on X") }, url)
            } else {
                (
                    s(&it["title"]).or_else(|| s(&it["name"])).unwrap_or_default(),
                    s(&it["url"]).or_else(|| s(&it["link"])).unwrap_or_default(),
                )
            };
            let snippet = s(&it["snippet"])
                .or_else(|| s(&it["content"]))
                .or_else(|| s(&it["description"]))
                .or_else(|| s(&it["highlights"][0]))
                .or_else(|| s(&it["snippets"][0]))
                .or_else(|| s(&it["text"]).map(|t| t.chars().take(300).collect()))
                .unwrap_or_default();
            let published =
                ["published_date", "publishedDate", "date", "page_age", "createdAt", "published_at"].iter().find_map(|k| s(&it[*k]));
            json!({ "title": title, "url": url, "snippet": snippet, "published_at": published, "score": it["score"].as_f64() })
        })
        .collect()
}

pub fn fetch_request(c: &reqwest::Client, id: &str, key: &str, base: &str, url: &str, fmt: &str) -> reqwest::RequestBuilder {
    match id {
        "jina-reader" => {
            let r = c.post(format!("{base}/")).header("x-respond-with", fmt).json(&json!({ "url": url }));
            if key.is_empty() {
                r
            } else {
                r.bearer_auth(key)
            }
        }
        "firecrawl" => c.post(format!("{base}/scrape")).bearer_auth(key).json(&json!({ "url": url, "formats": [fmt] })),
        "tavily" => {
            c.post(format!("{base}/extract")).bearer_auth(key).json(&json!({ "urls": [url], "extract_depth": "basic", "format": fmt }))
        }
        "exa" => c.post(format!("{base}/contents")).header("x-api-key", key).json(&json!({ "ids": [url], "text": true })),
        // Fetch lives on its own host, separate from TinyFish search.
        "tinyfish" => c.post("https://api.fetch.tinyfish.ai").header("X-API-Key", key).json(&json!({ "urls": [url], "format": fmt })),
        _ => unreachable!("not a fetch provider: {id}"),
    }
}

/// (title, content) from a fetch response; Jina Reader answers in plain text.
pub fn normalize_fetch(id: &str, body: &str) -> Option<(Option<String>, String)> {
    if id == "jina-reader" {
        let title = body.lines().find_map(|l| l.trim().strip_prefix("Title:").map(|t| t.trim().to_string()));
        return (!body.trim().is_empty()).then(|| (title, body.to_string()));
    }
    let v: Value = serde_json::from_str(body).ok()?;
    let (title, text) = match id {
        "firecrawl" => {
            let d = &v["data"];
            (s(&d["metadata"]["title"]), s(&d["markdown"]).or_else(|| s(&d["html"])).or_else(|| s(&d["text"])))
        }
        "tavily" => (None, s(&v["results"][0]["raw_content"])),
        "exa" => (s(&v["results"][0]["title"]), s(&v["results"][0]["text"])),
        _ => (s(&v["results"][0]["title"]), s(&v["results"][0]["text"])),
    };
    text.map(|t| (title, t))
}

/// Shared failover loop: tries each candidate until one answers 2xx and parses.
async fn first_ok<T>(
    engine: &GatewayEngine,
    cands: Vec<(&'static Provider, String, String)>,
    build: impl Fn(&reqwest::Client, &Provider, &str, &str) -> reqwest::RequestBuilder,
    parse: impl Fn(&Provider, &str) -> Option<T>,
) -> Result<(&'static Provider, T), ChatError> {
    let mut last = String::new();
    for (p, key, base) in cands {
        let res = build(&engine.http_client, p, &key, &base).timeout(Duration::from_secs(30)).send().await;
        match res {
            Ok(r) if r.status().is_success() => match r.text().await.ok().and_then(|b| parse(p, &b)) {
                Some(out) => return Ok((p, out)),
                None => last = format!("{}: unreadable response", p.id),
            },
            Ok(r) => {
                last = format!("{}: HTTP {} {}", p.id, r.status(), r.text().await.unwrap_or_default().chars().take(200).collect::<String>())
            }
            Err(e) => last = format!("{}: {e}", p.id),
        }
    }
    Err(err(502, format!("No search provider could respond: {last}")))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_basic_html(input: &str) -> String {
    let mut no_tags = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => no_tags.push(ch),
            _ => {}
        }
    }
    no_tags
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_xml_tag<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim())
}

/// Fast, ISP-friendly zero-key search fallback:
/// 1. Bing News RSS (`bing.com/news/search?format=rss`) — real articles with unwrapped direct URLs & dates.
/// 2. Google News RSS (`news.google.com/rss/search`) — secondary live news & current events index.
/// 3. Wikipedia API (`en.wikipedia.org/w/api.php`) — reliable general/technical knowledge fallback.
/// 4. DuckDuckGo HTML — final fallback in regions where DuckDuckGo is reachable.
///
/// (Never uses `www.bing.com/search?format=rss`, which serves anti-bot decoy results.)
async fn zero_key_search_fallback(client: &reqwest::Client, q: &str, n: usize) -> Result<(&'static str, Vec<Value>), ChatError> {
    let ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    // 1. Bing News RSS (direct unwrapped URLs, real snippets & timestamps)
    if let Ok(resp) = client
        .get("https://www.bing.com/news/search")
        .header("User-Agent", ua)
        .query(&[("q", q), ("format", "rss"), ("count", &n.to_string())])
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(xml) = resp.text().await {
                let mut items = Vec::new();
                for item_block in xml.split("<item>").skip(1) {
                    if items.len() >= n {
                        break;
                    }
                    let Some(end_idx) = item_block.find("</item>") else { continue };
                    let inner = &item_block[..end_idx];
                    let Some(raw_link) = extract_xml_tag(inner, "link").map(decode_basic_html) else {
                        continue;
                    };
                    let url = if let Some(u_pos) = raw_link.find("url=") {
                        let enc = raw_link[u_pos + 4..].split('&').next().unwrap_or("");
                        percent_decode(enc)
                    } else {
                        raw_link
                    };
                    if !url.starts_with("http") {
                        continue;
                    }
                    let title = extract_xml_tag(inner, "title").map(decode_basic_html).unwrap_or_default();
                    let snippet = extract_xml_tag(inner, "description").map(decode_basic_html).unwrap_or_default();
                    let published = extract_xml_tag(inner, "pubDate").map(decode_basic_html);
                    items.push(json!({
                        "title": title,
                        "url": url,
                        "snippet": snippet,
                        "published_at": published,
                        "score": Value::Null
                    }));
                }
                if !items.is_empty() {
                    return Ok(("bing-news", items));
                }
            }
        }
    }

    // 2. Google News RSS
    if let Ok(resp) = client
        .get("https://news.google.com/rss/search")
        .header("User-Agent", ua)
        .query(&[("q", q), ("hl", "en-US"), ("gl", "US"), ("ceid", "US:en")])
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(xml) = resp.text().await {
                let mut items = Vec::new();
                for item_block in xml.split("<item>").skip(1) {
                    if items.len() >= n {
                        break;
                    }
                    let Some(end_idx) = item_block.find("</item>") else { continue };
                    let inner = &item_block[..end_idx];
                    let Some(url) = extract_xml_tag(inner, "link").map(decode_basic_html).filter(|u| u.starts_with("http")) else {
                        continue;
                    };
                    let title = extract_xml_tag(inner, "title").map(decode_basic_html).unwrap_or_default();
                    let snippet = extract_xml_tag(inner, "description").map(decode_basic_html).unwrap_or_default();
                    let published = extract_xml_tag(inner, "pubDate").map(decode_basic_html);
                    items.push(json!({
                        "title": title,
                        "url": url,
                        "snippet": snippet,
                        "published_at": published,
                        "score": Value::Null
                    }));
                }
                if !items.is_empty() {
                    return Ok(("google-news", items));
                }
            }
        }
    }

    // 3. Wikipedia Search API (general/technical knowledge when no news hits)
    if let Ok(resp) = client
        .get("https://en.wikipedia.org/w/api.php")
        .header("User-Agent", "eay-gateway/0.8 (https://github.com/nannndev/eay-gateway)")
        .query(&[("action", "query"), ("list", "search"), ("srsearch", q), ("srlimit", &n.to_string()), ("format", "json")])
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                let items: Vec<Value> = v["query"]["search"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(n)
                    .map(|it| {
                        let title = it["title"].as_str().unwrap_or("").to_string();
                        let slug = title.replace(' ', "_");
                        let url = format!("https://en.wikipedia.org/wiki/{slug}");
                        let snippet = decode_basic_html(it["snippet"].as_str().unwrap_or(""));
                        json!({
                            "title": title,
                            "url": url,
                            "snippet": snippet,
                            "published_at": it["timestamp"].as_str(),
                            "score": Value::Null
                        })
                    })
                    .collect();
                if !items.is_empty() {
                    return Ok(("wikipedia", items));
                }
            }
        }
    }

    let ddg = duckduckgo_fallback(client, q, n).await?;
    Ok(("duckduckgo", ddg))
}
async fn duckduckgo_fallback(client: &reqwest::Client, q: &str, n: usize) -> Result<Vec<Value>, ChatError> {
    let html = client
        .post("https://html.duckduckgo.com/html/")
        .header(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .form(&[("q", q)])
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| err(502, format!("Web search fallback failed: {e}")))?
        .text()
        .await
        .map_err(|e| err(502, format!("Web search fallback unreadable: {e}")))?;

    let mut out = Vec::new();
    for block in html.split("class=\"result__body\"").skip(1) {
        if out.len() >= n {
            break;
        }
        let Some(a_idx) = block.find("class=\"result__a\"") else { continue };
        let after_a = &block[a_idx..];
        let href = after_a
            .find("href=\"")
            .and_then(|h| {
                let s = &after_a[h + 6..];
                s.find('"').map(|end| &s[..end])
            })
            .unwrap_or("")
            .replace("&amp;", "&");
        if href.is_empty() {
            continue;
        }
        let url = if let Some(uddg_pos) = href.find("uddg=") {
            let enc = href[uddg_pos + 5..].split('&').next().unwrap_or("");
            percent_decode(enc)
        } else if href.starts_with("//") {
            format!("https:{href}")
        } else {
            href
        };
        if !url.starts_with("http") {
            continue;
        }
        let title_raw = after_a
            .find('>')
            .and_then(|gt| {
                let s = &after_a[gt + 1..];
                s.find("</a>").map(|end| &s[..end])
            })
            .unwrap_or("");
        let title = decode_basic_html(title_raw);
        let snippet_raw = block
            .find("class=\"result__snippet\"")
            .and_then(|sn| {
                let s = &block[sn..];
                let gt = s.find('>')?;
                let inner = &s[gt + 1..];
                inner.find("</a>").or_else(|| inner.find("</div>")).map(|end| &inner[..end])
            })
            .unwrap_or("");
        let snippet = decode_basic_html(snippet_raw);
        out.push(json!({
            "title": title,
            "url": url,
            "snippet": snippet,
            "published_at": Value::Null,
            "score": Value::Null
        }));
    }
    Ok(out)
}

pub async fn web_search(engine: &GatewayEngine, req: SearchRequest) -> Result<Value, ChatError> {
    let q = req.query.trim();
    if q.is_empty() {
        return Err(err(400, "query is required".into()));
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
            let (prov, results) = zero_key_search_fallback(&engine.http_client, q, n as usize).await?;
            Ok(json!({ "provider": prov, "query": q, "results": results }))
        }
        Err(e) => Err(e),
    }
}

pub const WEB_SERVER: &str = "eay_web";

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
                Err(e) => format!("Web search error: {}", e.body["error"]["message"].as_str().unwrap_or("failed")),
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
                Err(e) => format!("Web fetch error for {url}: {}", e.body["error"]["message"].as_str().unwrap_or("failed")),
            }
        }
        other => format!("Unknown web tool: {other}"),
    }
}

pub async fn web_fetch(engine: &GatewayEngine, req: FetchRequest) -> Result<Value, ChatError> {
    let url = req.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(err(400, "url must start with http:// or https://".into()));
    }
    let fmt = req.format.as_deref().filter(|f| matches!(*f, "text" | "html")).unwrap_or("markdown");
    let cands = candidates(engine, FETCH_PROVIDERS, req.provider.as_deref())?;
    let (p, (title, content)) =
        first_ok(engine, cands, |c, p, key, base| fetch_request(c, p.id, key, base, url, fmt), |p, body| normalize_fetch(p.id, body))
            .await?;
    Ok(json!({ "provider": p.id, "url": url, "title": title, "format": fmt, "content": content }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_provider_is_a_search_provider() {
        for id in SEARCH_PROVIDERS.iter().chain(FETCH_PROVIDERS) {
            let p = crate::providers::find_provider_by_id(id).unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(p.family, SEARCH, "{id}");
            assert!(!p.serves_chat());
        }
    }

    #[test]
    fn every_search_provider_builds_a_request() {
        let c = reqwest::Client::new();
        for id in SEARCH_PROVIDERS {
            let p = crate::providers::find_provider_by_id(id).unwrap();
            let base = if p.base_url.is_empty() { "http://x" } else { p.base_url };
            let r = search_request(&c, id, "k", base, "rust lang", 5, false).build().unwrap();
            assert!(r.url().as_str().starts_with("http"), "{id}");
        }
        for id in FETCH_PROVIDERS {
            let p = crate::providers::find_provider_by_id(id).unwrap();
            fetch_request(&c, id, "k", p.base_url, "https://a.b", "markdown").build().unwrap();
        }
    }

    #[test]
    fn normalizes_differently_shaped_responses() {
        let serper = json!({"organic":[{"title":"T","link":"https://a","snippet":"S","date":"2026"}]});
        let r = normalize_search("serper", &serper, false, 5);
        assert_eq!(r[0]["url"], "https://a");
        assert_eq!(r[0]["snippet"], "S");
        assert_eq!(r[0]["published_at"], "2026");

        let brave = json!({"web":{"results":[{"title":"B","url":"https://b","description":"D"}]}});
        assert_eq!(normalize_search("brave-search", &brave, false, 5)[0]["snippet"], "D");

        let you = json!({"results":{"news":[{"title":"Y","url":"https://y","snippets":["first"]}]}});
        assert_eq!(normalize_search("youcom", &you, true, 5)[0]["snippet"], "first");

        let x = json!({"tweets":[{"id":"9","author":{"username":"u"},"text":"hi"}]});
        let r = normalize_search("xquik", &x, false, 5);
        assert_eq!(r[0]["url"], "https://x.com/u/status/9");
        assert_eq!(r[0]["snippet"], "hi");

        let many = json!({"results":[{"url":"1"},{"url":"2"},{"url":"3"}]});
        assert_eq!(normalize_search("tavily", &many, false, 2).len(), 2);
    }

    #[test]
    fn normalizes_fetch_responses() {
        assert_eq!(normalize_fetch("jina-reader", "Title: Hello\n\nbody").unwrap().0.as_deref(), Some("Hello"));
        let fc = r##"{"data":{"markdown":"# M","metadata":{"title":"FT"}}}"##;
        assert_eq!(normalize_fetch("firecrawl", fc).unwrap(), (Some("FT".into()), "# M".into()));
        assert!(normalize_fetch("tavily", r#"{"results":[]}"#).is_none());
    }
}
