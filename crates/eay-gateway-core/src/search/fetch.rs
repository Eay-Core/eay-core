use super::*;
use crate::engine::{ChatError, GatewayEngine};
use serde_json::{json, Value};
use std::time::Duration;

pub async fn web_fetch(engine: &GatewayEngine, req: FetchRequest) -> Result<Value, ChatError> {
    let url = req.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ChatError::BadRequest("url must start with http:// or https://".into()));
    }
    let fmt = req.format.as_deref().filter(|f| matches!(*f, "text" | "html")).unwrap_or("markdown");
    let explicit = req.provider.as_deref().map(str::trim).is_some_and(|p| !p.is_empty());
    let via_provider = match candidates(engine, FETCH_PROVIDERS, req.provider.as_deref()) {
        Ok(cands) => {
            first_ok(engine, cands, |c, p, key, base| fetch_request(c, p.id, key, base, url, fmt), |p, body| normalize_fetch(p.id, body))
                .await
                .map(|(p, out)| (p.id, out))
        }
        Err(e) => Err(e),
    };
    let (provider, (title, content)) = match via_provider {
        Ok(ok) => ok,
        // Reader services down or blocked (Jina is often unreachable from some ISPs): read the page directly.
        Err(e) if !explicit && fmt != "html" => match direct_fetch(url).await {
            Ok(out) => ("direct", out),
            Err(direct_err) => {
                let first = e.message().to_string();
                return Err(ChatError::BadGateway(format!("{first}; direct fetch: {direct_err}")));
            }
        },
        Err(e) => return Err(e),
    };
    Ok(json!({ "provider": provider, "url": url, "title": title, "format": fmt, "content": content }))
}

/// Largest page body the direct fallback downloads.
pub(super) const DIRECT_FETCH_MAX_BYTES: usize = 3 * 1024 * 1024;

/// True for addresses a web page must never make the gateway call (its own admin API, the LAN).
pub(super) fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1])
        }
        std::net::IpAddr::V6(v6) => {
            let seg = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || (seg & 0xfe00) == 0xfc00
                || (seg & 0xffc0) == 0xfe80
                || v6.to_ipv4_mapped().is_some_and(|v4| is_private_ip(std::net::IpAddr::V4(v4)))
        }
    }
}

pub(super) fn is_blocked_host(host: &str) -> bool {
    let h = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h.parse::<std::net::IpAddr>().is_ok_and(is_private_ip)
}

/// Fetches a public page straight from this machine and turns its HTML into readable text.
pub(super) async fn direct_fetch(url: &str) -> Result<(Option<String>, String), String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("invalid url: {e}"))?;
    let host = parsed.host_str().ok_or("url has no host")?.to_string();
    if is_blocked_host(&host) {
        return Err("refusing to fetch a local or private address".into());
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addrs: Vec<_> = tokio::net::lookup_host((host.as_str(), port)).await.map_err(|e| format!("cannot resolve {host}: {e}"))?.collect();
    if addrs.is_empty() || addrs.iter().any(|a| is_private_ip(a.ip())) {
        return Err("refusing to fetch a local or private address".into());
    }
    // shortcut: redirects are checked by literal host/IP only; a public name that redirects to a name
    // resolving privately is not caught. Resolve each hop if this fallback ever serves untrusted callers.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() >= 5 || a.url().host_str().is_none_or(is_blocked_host) {
                a.stop()
            } else {
                a.follow()
            }
        }))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(parsed)
        .header("User-Agent", BROWSER_UA)
        .header("Accept", "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5")
        .header("Accept-Language", "en-US,en;q=0.9,id;q=0.8")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let is_html = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_none_or(|ct| ct.contains("html"));
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        body.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
        if body.len() > DIRECT_FETCH_MAX_BYTES {
            break;
        }
    }
    let text = String::from_utf8_lossy(&body);
    let (title, content) = if is_html { html_to_text(&text) } else { (None, text.into_owned()) };
    if content.trim().is_empty() {
        return Err("page has no readable text (it may need JavaScript)".into());
    }
    Ok((title, content))
}

/// Rough HTML → text: drops scripts/styles/nav chrome, keeps block structure as line breaks.
pub(super) fn html_to_text(html: &str) -> (Option<String>, String) {
    let lower = html.to_ascii_lowercase();
    let title = lower.find("<title").and_then(|i| {
        let start = i + lower[i..].find('>')? + 1;
        let end = start + lower[start..].find("</title>")?;
        Some(decode_basic_html(html[start..end].trim())).filter(|t| !t.is_empty())
    });
    // Prefer the main content container when the page has one.
    let (from, to) = ["<article", "<main"]
        .iter()
        .find_map(|tag| {
            let i = lower.find(tag)?;
            let close = format!("</{}>", &tag[1..]);
            let j = lower.rfind(&close)?;
            (j > i).then_some((i, j))
        })
        .unwrap_or((0, html.len()));
    let (src, low) = (&html[from..to], &lower[from..to]);

    let mut out = String::with_capacity(src.len() / 3);
    let mut i = 0;
    while i < src.len() {
        if low[i..].starts_with('<') {
            let skip_block = ["script", "style", "noscript", "svg", "nav", "footer", "header", "form", "iframe"]
                .iter()
                .find(|t| low[i + 1..].starts_with(*t) && low[i + 1 + t.len()..].starts_with(|c: char| c == '>' || c.is_whitespace()));
            if let Some(t) = skip_block {
                let close = format!("</{t}>");
                i = low[i..].find(&close).map(|e| i + e + close.len()).unwrap_or(src.len());
                continue;
            }
            let end = low[i..].find('>').map(|e| i + e + 1).unwrap_or(src.len());
            let tag = &low[i..end];
            let name = tag.trim_start_matches(['<', '/']).split(|c: char| c == '>' || c.is_whitespace()).next().unwrap_or("");
            if matches!(
                name,
                "p" | "br"
                    | "div"
                    | "li"
                    | "tr"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "section"
                    | "table"
                    | "ul"
                    | "ol"
                    | "blockquote"
            ) {
                out.push('\n');
                if name == "li" && !tag.starts_with("</") {
                    out.push_str("- ");
                }
            }
            i = end;
        } else {
            let next = low[i..].find('<').map(|e| i + e).unwrap_or(src.len());
            out.push_str(&src[i..next]);
            i = next;
        }
    }
    let decoded = decode_basic_html(&out);
    let text = decoded
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (title, text)
}
