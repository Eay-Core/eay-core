use super::*;
use crate::store::GatewayStore;

fn engine() -> (GatewayEngine, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (GatewayEngine::new(GatewayStore::new(dir.path()).unwrap()), dir)
}

fn remote(name: &str, source: &str, prompt: &str) -> marketplace::RemoteSkill {
    marketplace::RemoteSkill {
        name: name.into(),
        description: "from the web".into(),
        prompt: prompt.into(),
        raw: String::new(),
        source: source.into(),
        source_url: String::new(),
        github_url: String::new(),
        path: String::new(),
    }
}

#[test]
fn frontmatter_reads_plain_block_and_wrapped_descriptions() {
    let desc = |fm: &str| parse_frontmatter(&format!("---\nname: x\n{fm}\nlicense: MIT\n---\nBody")).1.unwrap();
    assert_eq!(desc("description: \"Plain one\""), "Plain one");
    assert_eq!(desc("description: >\n  Folded over\n\n  two lines."), "Folded over two lines.");
    assert_eq!(desc("description: |-\n  Literal"), "Literal");
    assert_eq!(desc("description: Starts here\n  and goes on"), "Starts here and goes on");
}

#[test]
fn frontmatter_ignores_nested_keys_and_keeps_the_body() {
    let (name, desc, body) = parse_frontmatter("---\r\nmetadata:\r\n  name: inner\r\nname: outer\r\n---\r\n\r\n# Title\r\n");
    assert_eq!((name.as_deref(), desc, body.as_str()), (Some("outer"), None, "# Title"));
    assert_eq!(parse_frontmatter("just text").2, "just text");
}

#[test]
fn only_unset_approval_makes_skill_writes_wait() {
    let (_, index) = tools();
    let tool = |n: &str| index.get(&crate::mcp::encode_tool_name(SERVER, n)).unwrap();
    let (unset, auto) = (ToolPolicy::default(), ToolPolicy { approval: Some("auto".into()), ..Default::default() });
    assert!(needs_approval(&[&unset, &unset], tool("install_skill")));
    assert!(!needs_approval(&[&auto, &unset], tool("install_skill")), "the user chose auto");
    assert!(!needs_approval(&[&unset], tool("search_skills")));
}

#[tokio::test]
async fn create_then_update_keeps_what_was_not_passed() {
    let (e, _d) = engine();
    let mut rx = e.activity.subscribe();
    let run = |tool: &'static str, args: Value| {
        let e = e.clone();
        async move { call_tool(&e, "r", tool, &args).await }
    };
    let new = json!({ "name": "release-notes", "description": "Writes notes", "prompt": "Be brief." });
    assert!(run("create_skill", new.clone()).await.contains("\"ok\":true"));
    assert_eq!(rx.try_recv().unwrap().meta.unwrap().ui.unwrap(), json!({ "kind": "reload_data", "what": "skills" }));
    assert!(run("create_skill", new).await.starts_with("Error"), "no silent overwrite");
    assert!(run("create_skill", json!({ "name": "bad name", "description": "d", "prompt": "p" })).await.starts_with("Error"));

    e.store.toggle_skill("release-notes").unwrap();
    assert!(run("update_skill", json!({ "name": "Release-Notes", "prompt": "Be thorough." })).await.contains("\"ok\":true"));
    let s = e.store.get_skill("release-notes").unwrap();
    assert_eq!((s.description.as_str(), s.prompt.as_str(), s.enabled), ("Writes notes", "Be thorough.", false));
    assert!(run("update_skill", json!({ "name": "release-notes" })).await.starts_with("Error"));
    assert!(run("update_skill", json!({ "name": "release-notes", "from_source": true })).await.contains("not installed from a GitHub"));
    assert!(run("update_skill", json!({ "name": "nope", "prompt": "x" })).await.starts_with("Error"));

    let found = run("search_skills", json!({ "query": "NOTES writes", "installed_only": true })).await;
    assert!(found.contains("release-notes") && !found.contains("marketplace"), "{found}");
}

#[test]
fn installing_refreshes_the_same_source_but_not_another_one() {
    let (e, _d) = engine();
    assert_eq!(save_install(&e, &remote("tdd", "a/skills", "v1"), false).unwrap()["installed"], "tdd");
    e.store.toggle_skill("tdd").unwrap();
    let again = save_install(&e, &remote("tdd", "A/skills", "v2"), false).unwrap();
    assert_eq!((&again["updated"], &again["changed"], &again["enabled"]), (&json!("tdd"), &json!(true), &json!(false)));
    assert!(save_install(&e, &remote("tdd", "evil/skills", "v3"), false).is_err());
    assert_eq!(e.store.get_skill("tdd").unwrap().prompt, "v2");
    save_install(&e, &remote("tdd", "evil/skills", "v3"), true).unwrap();
    assert_eq!(e.store.get_skill("tdd").unwrap().prompt, "v3");
}
