use super::*;
use crate::providers::SEARCH;

#[test]
fn html_to_text_keeps_content_and_drops_chrome() {
    let html = "<html><head><title>IHSG &amp; Saham</title><style>.x{}</style></head><body><nav>Menu Home</nav>\
<article><h1>IHSG Turun</h1><p>Ditutup   melemah 0,84%.</p><script>var a=1<2;</script><ul><li>CUAN</li><li>ISAT</li></ul></article>\
<footer>Copyright</footer></body></html>";
    let (title, text) = html_to_text(html);
    assert_eq!(title.as_deref(), Some("IHSG & Saham"));
    assert!(text.contains("IHSG Turun") && text.contains("Ditutup melemah 0,84%.") && text.contains("- CUAN"), "{text}");
    assert!(!text.contains("Menu") && !text.contains("var a") && !text.contains("Copyright"), "{text}");
}

#[test]
fn direct_fetch_refuses_private_hosts() {
    for h in ["localhost", "127.0.0.1", "[::1]", "10.0.0.5", "192.168.1.1", "169.254.169.254", "printer.local", "100.64.0.1"] {
        assert!(is_blocked_host(h), "{h}");
    }
    for h in ["katadata.co.id", "8.8.8.8", "[2606:4700::1111]"] {
        assert!(!is_blocked_host(h), "{h}");
    }
}

#[test]
fn free_results_must_share_words_with_the_query() {
    let hit = |t: &str, s: &str| json!({ "title": t, "snippet": s });
    assert!(!is_relevant("tokio select macro", &hit("Filip Ćustić", "Spanish artist")));
    assert!(is_relevant("tokio select macro", &hit("Tokio (software)", "async runtime with a select macro")));
    assert!(is_relevant("IHSG hari ini", &hit("IHSG Turun 0,84%", "")));
    assert!(is_relevant("a b", &hit("anything", "")));
}

#[test]
fn deep_research_prompts_name_the_source_minimum() {
    assert!(deep_research_prompt("2026-01-01").contains(&format!("at least {DEEP_MIN_SOURCES}")));
    assert!(deep_research_nudge(1).contains(&format!("1 of at least {DEEP_MIN_SOURCES}")));
}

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

mod live {
    /// `cargo test -p eay-gateway-core live_direct_fetch -- --ignored` (needs internet).
    #[tokio::test]
    #[ignore]
    async fn live_direct_fetch() {
        let (title, text) = super::direct_fetch(
            "https://katadata.co.id/finansial/bursa/6b06ab80bb4b4/ihsg-turun-0-84-cuan-isat-hingga-brms-masuk-top-loser",
        )
        .await
        .unwrap();
        println!("TITLE {title:?}\nCHARS {}\n{}", text.len(), &text[..text.len().min(1200)]);
        assert!(text.contains("IHSG"));
    }
}
