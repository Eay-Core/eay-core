//! Web search (`/v1/search`) and page fetch (`/v1/fetch`) over the connected search providers,
//! normalized to one result shape, with failover across providers.

use crate::engine::{ChatError, GatewayEngine};
use crate::providers::{find_provider_by_alias, Provider, PROVIDERS, SEARCH};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

const SEARCH_PROVIDERS: &[&str] = &[
    "tavily", "exa", "brave-search", "serper", "searchapi", "google-pse", "linkup", "youcom", "searxng", "tinyfish", "ollama-search", "xquik",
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
            let p = find_provider_by_alias(w).filter(|p| ops.contains(&p.id)).ok_or_else(|| err(400, format!("'{w}' does not support this")))?;
            Some(p.id)
        }
        None => None,
    };
    let out: Vec<_> = PROVIDERS
        .iter()
        .filter(|p| p.family == SEARCH && ops.contains(&p.id) && wanted.map(|w| w == p.id).unwrap_or(true))
        .filter_map(|p| {
            let rec = engine.store.get_provider_record(p.id)?;
            if !rec.enabled {
                return None;
            }
            let key = engine.store.get_provider_key(p.id).unwrap_or_default();
            if p.needs_key && key.is_empty() {
                return None;
            }
            let base = rec.base_url.filter(|b| !b.trim().is_empty()).unwrap_or_else(|| p.base_url.to_string());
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
        "serper" => c.post(format!("{base}/{}", if news { "news" } else { "search" })).header("X-API-Key", key).json(&json!({ "q": q, "num": n })),
        "searchapi" => c.get(format!("{base}/search")).query(&[("engine", if news { "google_news" } else { "google" }), ("q", q), ("api_key", key)]),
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
                let url = if user.is_empty() { format!("https://x.com/i/web/status/{tid}") } else { format!("https://x.com/{user}/status/{tid}") };
                (if user.is_empty() { "X post".to_string() } else { format!("@{user} on X") }, url)
            } else {
                (s(&it["title"]).or_else(|| s(&it["name"])).unwrap_or_default(), s(&it["url"]).or_else(|| s(&it["link"])).unwrap_or_default())
            };
            let snippet = s(&it["snippet"])
                .or_else(|| s(&it["content"]))
                .or_else(|| s(&it["description"]))
                .or_else(|| s(&it["highlights"][0]))
                .or_else(|| s(&it["snippets"][0]))
                .or_else(|| s(&it["text"]).map(|t| t.chars().take(300).collect()))
                .unwrap_or_default();
            let published = ["published_date", "publishedDate", "date", "page_age", "createdAt", "published_at"]
                .iter()
                .find_map(|k| s(&it[*k]));
            json!({ "title": title, "url": url, "snippet": snippet, "published_at": published, "score": it["score"].as_f64() })
        })
        .collect()
}

pub fn fetch_request(c: &reqwest::Client, id: &str, key: &str, base: &str, url: &str, fmt: &str) -> reqwest::RequestBuilder {
    match id {
        "jina-reader" => {
            let r = c.post(format!("{base}/")).header("x-respond-with", fmt).json(&json!({ "url": url }));
            if key.is_empty() { r } else { r.bearer_auth(key) }
        }
        "firecrawl" => c.post(format!("{base}/scrape")).bearer_auth(key).json(&json!({ "url": url, "formats": [fmt] })),
        "tavily" => c.post(format!("{base}/extract")).bearer_auth(key).json(&json!({ "urls": [url], "extract_depth": "basic", "format": fmt })),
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
            Ok(r) => last = format!("{}: HTTP {} {}", p.id, r.status(), r.text().await.unwrap_or_default().chars().take(200).collect::<String>()),
            Err(e) => last = format!("{}: {e}", p.id),
        }
    }
    Err(err(502, format!("No search provider could respond: {last}")))
}

pub async fn web_search(engine: &GatewayEngine, req: SearchRequest) -> Result<Value, ChatError> {
    let q = req.query.trim();
    if q.is_empty() {
        return Err(err(400, "query is required".into()));
    }
    let n = req.max_results.unwrap_or(5).clamp(1, 20);
    let news = req.search_type.as_deref() == Some("news");
    let cands = candidates(engine, SEARCH_PROVIDERS, req.provider.as_deref())?;
    let (p, results) = first_ok(
        engine,
        cands,
        |c, p, key, base| search_request(c, p.id, key, base, q, n, news),
        |p, body| serde_json::from_str::<Value>(body).ok().map(|v| normalize_search(p.id, &v, news, n as usize)),
    )
    .await?;
    Ok(json!({ "provider": p.id, "query": q, "results": results }))
}

pub async fn web_fetch(engine: &GatewayEngine, req: FetchRequest) -> Result<Value, ChatError> {
    let url = req.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(err(400, "url must start with http:// or https://".into()));
    }
    let fmt = req.format.as_deref().filter(|f| matches!(*f, "text" | "html")).unwrap_or("markdown");
    let cands = candidates(engine, FETCH_PROVIDERS, req.provider.as_deref())?;
    let (p, (title, content)) =
        first_ok(engine, cands, |c, p, key, base| fetch_request(c, p.id, key, base, url, fmt), |p, body| normalize_fetch(p.id, body)).await?;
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
