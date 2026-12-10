use crate::engine::{ChatError, GatewayEngine};
use crate::providers::{find_provider_by_alias, Provider, PROVIDERS, SEARCH};
use serde_json::{json, Value};
use std::time::Duration;

/// Connected providers that support `ops`, as (provider, key, base). A named provider narrows it to that one.
pub(super) fn candidates(
    engine: &GatewayEngine,
    ops: &[&str],
    wanted: Option<&str>,
) -> Result<Vec<(&'static Provider, String, String)>, ChatError> {
    let wanted = match wanted.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => {
            let p = find_provider_by_alias(w)
                .filter(|p| ops.contains(&p.id))
                .ok_or_else(|| ChatError::BadRequest(format!("'{w}' does not support this")))?;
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
        return Err(ChatError::BadRequest("No connected provider can serve this; connect one under Providers".into()));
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

pub(super) fn s(v: &Value) -> Option<String> {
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
pub(super) async fn first_ok<T>(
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
    Err(ChatError::BadGateway(format!("No search provider could respond: {last}")))
}
