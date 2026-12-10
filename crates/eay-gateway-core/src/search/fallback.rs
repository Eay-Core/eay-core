use crate::engine::ChatError;
use serde_json::{json, Value};
use std::time::Duration;

pub(super) fn percent_decode(s: &str) -> String {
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

pub(super) fn decode_basic_html(input: &str) -> String {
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

pub(super) fn extract_xml_tag<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim())
}

pub(super) const BROWSER_UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Message when no keyed provider is connected and every free source came back empty or blocked.
pub(super) const NO_PROVIDER_HINT: &str = "No results from the free sources (news RSS, Wikipedia, DuckDuckGo; DuckDuckGo is often blocked by ISPs). For reliable web and docs search, connect a search provider (Brave Search, Tavily, Serper, Exa or SearXNG) in Gateway → Providers.";

/// Zero-key search when no search provider is connected. Free sources, in an order that fits the
/// query type, first non-empty wins:
/// - `news`: Bing News RSS → Google News RSS → DuckDuckGo → Wikipedia
/// - `web`:  Wikipedia → DuckDuckGo HTML → Bing News RSS → Google News RSS
///
/// (Never uses `www.bing.com/search`, which serves anti-bot decoy results to scripts.)
pub(super) async fn zero_key_search_fallback(
    client: &reqwest::Client,
    q: &str,
    n: usize,
    news: bool,
) -> Result<(&'static str, Vec<Value>), ChatError> {
    let order: &[&str] = if news {
        &["bing-news", "google-news", "duckduckgo", "wikipedia"]
    } else {
        &["wikipedia", "duckduckgo", "bing-news", "google-news"]
    };
    for src in order {
        let found = match *src {
            "bing-news" => bing_news(client, q, n).await,
            "google-news" => google_news(client, q, n).await,
            "wikipedia" => wikipedia(client, q, n).await,
            _ => duckduckgo_fallback(client, q, n).await.ok(),
        };
        // Free sources fuzzy-match (Wikipedia "did you mean"), so drop hits that share too little with the query.
        let items: Vec<Value> = found.unwrap_or_default().into_iter().filter(|it| is_relevant(q, it)).collect();
        if !items.is_empty() {
            return Ok((src, items));
        }
    }
    Err(ChatError::BadGateway(NO_PROVIDER_HINT.into()))
}

/// At least a third of the query's meaningful words (3+ chars) appear in the hit's title or snippet.
pub(super) fn is_relevant(q: &str, hit: &Value) -> bool {
    let words: Vec<String> = q.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 3).map(str::to_lowercase).collect();
    if words.is_empty() {
        return true;
    }
    let text = format!("{} {}", hit["title"].as_str().unwrap_or(""), hit["snippet"].as_str().unwrap_or("")).to_lowercase();
    let found = words.iter().filter(|w| text.contains(w.as_str())).count();
    found > 0 && found * 3 >= words.len()
}

pub(super) async fn bing_news(client: &reqwest::Client, q: &str, n: usize) -> Option<Vec<Value>> {
    let ua = BROWSER_UA;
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
                    return Some(items);
                }
            }
        }
    }

    None
}

pub(super) async fn google_news(client: &reqwest::Client, q: &str, n: usize) -> Option<Vec<Value>> {
    let ua = BROWSER_UA;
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
                    return Some(items);
                }
            }
        }
    }

    None
}

pub(super) async fn wikipedia(client: &reqwest::Client, q: &str, n: usize) -> Option<Vec<Value>> {
    // 3. Wikipedia Search API (general/technical knowledge when no news hits)
    if let Ok(resp) = client
        .get("https://en.wikipedia.org/w/api.php")
        .header("User-Agent", "eay-gateway/0.10 (https://github.com/Eay-Core/eay-core)")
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
                    return Some(items);
                }
            }
        }
    }

    None
}

pub(super) async fn duckduckgo_fallback(client: &reqwest::Client, q: &str, n: usize) -> Result<Vec<Value>, ChatError> {
    let html = client
        .post("https://html.duckduckgo.com/html/")
        .header("User-Agent", BROWSER_UA)
        .form(&[("q", q)])
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| ChatError::BadGateway(format!("Web search fallback failed: {e}")))?
        .text()
        .await
        .map_err(|e| ChatError::BadGateway(format!("Web search fallback unreadable: {e}")))?;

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
