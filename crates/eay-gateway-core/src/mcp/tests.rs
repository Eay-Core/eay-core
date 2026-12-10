use super::*;

#[test]
fn parses_claude_desktop_and_vscode_configs() {
    let cfg = json!({ "mcpServers": {
        "file system": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "~/Desktop"], "env": { "A": "1" } },
        "linear": { "type": "http", "url": "https://mcp.linear.app/mcp", "headers": { "Authorization": "Bearer x" } },
        "broken": { "disabled": true }
    }});
    let mut got = parse_client_config(&cfg);
    got.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].name, "file-system");
    assert_eq!(got[0].transport, "stdio");
    assert_eq!(got[0].args[2], "~/Desktop");
    assert_eq!(got[0].env["A"], "1");
    assert_eq!(got[1].transport, "http");
    assert_eq!(got[1].headers["Authorization"], "Bearer x");
    assert_eq!(parse_client_config(&json!({ "servers": { "x": { "command": "uvx" } } }))[0].command.as_deref(), Some("uvx"));
}

/// A stdio MCP server in sh that stays alive: logs its own spawn, answers any request id,
/// and keeps a counter in memory so the test can see whether calls hit the same process.
#[cfg(unix)]
fn counter_server(dir: &std::path::Path, name: &str) -> McpServerRecord {
    let log = dir.join("spawns");
    let script = format!(
        r#"echo x >> {log}; n=0
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  n=$((n+1))
  printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"call %s"}}]}}}}\n' "$id" "$n"
done"#,
        log = log.display()
    );
    McpServerRecord {
        name: name.into(),
        transport: "stdio".into(),
        command: Some("sh".into()),
        args: vec!["-c".into(), script],
        env: Default::default(),
        url: None,
        headers: Default::default(),
        account_label: None,
        enabled: true,
        updated_at: rand::random::<u32>() as f64,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_servers_are_reused_across_calls() {
    let dir = tempfile::tempdir().unwrap();
    let srv = counter_server(dir.path(), "counter-reuse");
    let http = Client::new();
    // initialize is call 1 inside the process, so tool calls report 2 and 3 from one process.
    assert_eq!(call_tool(&http, &srv, "t", json!({})).await.unwrap(), "call 2");
    assert_eq!(call_tool(&http, &srv, "t", json!({})).await.unwrap(), "call 3");
    assert_eq!(std::fs::read_to_string(dir.path().join("spawns")).unwrap().lines().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_changed_server_gets_a_fresh_process() {
    let dir = tempfile::tempdir().unwrap();
    let mut srv = counter_server(dir.path(), "counter-change");
    let http = Client::new();
    call_tool(&http, &srv, "t", json!({})).await.unwrap();
    srv.updated_at += 1.0;
    assert_eq!(call_tool(&http, &srv, "t", json!({})).await.unwrap(), "call 2");
    assert_eq!(std::fs::read_to_string(dir.path().join("spawns")).unwrap().lines().count(), 2);
}

#[test]
fn tool_policies_filter_by_mode_allow_and_deny_and_combine_strictly() {
    let read = McpToolRef { server: "fs".into(), tool: "read_file".into(), read_only: true };
    let write = McpToolRef { server: "fs".into(), tool: "write_file".into(), read_only: false };
    let gh = McpToolRef { server: "github".into(), tool: "create_issue".into(), read_only: false };

    let open = ToolPolicy::default();
    assert!(open.permits(&write) && open.is_empty());

    let ro = ToolPolicy { mode: Some("read_only".into()), ..Default::default() };
    assert!(ro.permits(&read) && !ro.permits(&write));

    let none = ToolPolicy { mode: Some("none".into()), ..Default::default() };
    assert!(!none.permits(&read));

    let only_fs = ToolPolicy { allow: Some(vec!["fs/*".into()]), deny: vec!["write_file".into()], ..Default::default() };
    assert!(only_fs.permits(&read) && !only_fs.permits(&write) && !only_fs.permits(&gh));
    let exact = ToolPolicy { allow: Some(vec!["github/create_issue".into()]), ..Default::default() };
    assert!(exact.permits(&gh) && !exact.permits(&read));

    // Agent allows github, key is read-only: the stricter rule wins.
    assert!(!all_permit(&[&exact, &ro], &gh));
    assert!(all_permit(&[&open, &open], &write));

    assert!(ToolPolicy { mode: Some("yolo".into()), ..Default::default() }.validate().is_err());
}

#[test]
fn long_or_odd_tool_names_are_shortened_and_resolvable() {
    let long_tool = "a".repeat(80);
    let mut idx = McpToolIndex::default();
    let shown = idx.insert("github", &long_tool);
    assert!(shown.len() <= MAX_TOOL_NAME, "{shown}");
    assert!(shown.starts_with("mcp__github__aaa"));
    assert_eq!(idx.resolve(&shown), Some(("github", long_tool.as_str())));
    let dotted = idx.insert("fs", "read.file");
    assert!(dotted.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'), "{dotted}");
    assert_eq!(idx.resolve(&dotted), Some(("fs", "read.file")));
    // Short valid names are unchanged and stable.
    assert_eq!(idx.insert("fs", "read_file"), "mcp__fs__read_file");
    assert_eq!(encode_tool_name("github", &long_tool), shown);
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_server_reports_its_stderr() {
    let srv = McpServerRecord {
        name: "broken-stderr".into(),
        transport: "stdio".into(),
        command: Some("sh".into()),
        args: vec!["-c".into(), "echo 'npm ERR! 404 package not found' >&2; exit 1".into()],
        env: Default::default(),
        url: None,
        headers: Default::default(),
        account_label: None,
        enabled: true,
        updated_at: 1.0,
    };
    let err = list_tools_openai(&Client::new(), &srv).await.unwrap_err();
    assert!(err.contains("npm ERR! 404 package not found"), "{err}");
}

#[test]
fn image_results_become_images_not_base64_text() {
    let res = json!({ "content": [
        { "type": "text", "text": "screenshot taken" },
        { "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" },
        { "type": "resource", "resource": { "uri": "file:///a.bin", "mimeType": "application/octet-stream", "blob": "AAAA" } }
    ]});
    let out = tool_output(&res);
    assert_eq!(out.images, ["data:image/png;base64,iVBORw0KGgo="]);
    assert!(!out.text.contains("iVBORw0KGgo"), "{}", out.text);
    assert!(out.text.contains("screenshot taken") && out.text.contains("[image 1 attached]") && out.text.contains("file:///a.bin"));
}

#[test]
fn expands_a_leading_tilde_only() {
    // Same lookup as the code: HOME, or USERPROFILE on Windows.
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap();
    assert_eq!(expand_home("~/Desktop"), format!("{home}/Desktop"));
    assert_eq!(expand_home("~"), home);
    assert_eq!(expand_home("a~/b"), "a~/b");
    assert_eq!(expand_home("-y"), "-y");
}

#[test]
fn encodes_and_parses_mcp_tool_names() {
    let encoded = encode_tool_name("filesystem", "read_file");
    assert_eq!(encoded, "mcp__filesystem__read_file");
    assert_eq!(parse_tool_name(&encoded), Some(("filesystem", "read_file")));
    assert_eq!(parse_tool_name("regular_tool"), None);
}
