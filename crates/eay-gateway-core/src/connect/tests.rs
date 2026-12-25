use super::*;

const URL: &str = "http://127.0.0.1:20129";

const SETTINGS: &str = r#"{
  "permissions": {
    "allow": [
      "Bash(ls:*)"
    ],
    "deny": ["Read(.env)", "WebFetch"]
  },
  "env": {
    "ANTHROPIC_BASE_URL": "https://proxy.example",
    "FOO": "1"
  },
  "model": "opus"
}
"#;

const CODEX: &str = r#"# my settings
model = "gpt-6.1-terra" # fast enough
approval_policy = "on-request"

# work account
[model_providers.corp]
name = "Corp"
base_url = "https://corp.example/v1"

[mcp_servers.docs] # keep
command = "docs-mcp"
"#;

/// The folder is deleted with its first field, which only the Unix tests read.
struct Home(#[allow(dead_code)] tempfile::TempDir, Dirs);

impl Home {
    fn new(claude: Option<&str>, codex: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let dirs = Dirs { claude: dir.path().join("claude"), codex: dir.path().join("codex"), antigravity: dir.path().join("antigravity") };
        for (folder, file, text) in [(&dirs.claude, "settings.json", claude), (&dirs.codex, "config.toml", codex)] {
            std::fs::create_dir_all(folder).unwrap();
            if let Some(text) = text {
                std::fs::write(folder.join(file), text).unwrap();
            }
        }
        Self(dir, dirs)
    }
    fn claude(&self) -> String {
        std::fs::read_to_string(self.1.claude.join("settings.json")).unwrap()
    }
    fn codex(&self) -> String {
        std::fs::read_to_string(self.1.codex.join("config.toml")).unwrap()
    }
    fn edit_codex(&self, from: &str, to: &str) {
        let text = self.codex();
        assert!(text.contains(from), "{text}");
        std::fs::write(self.1.codex.join("config.toml"), text.replace(from, to)).unwrap();
    }
}

#[test]
fn claude_code_is_connected_and_put_back_as_it_was() {
    let home = Home::new(Some(SETTINGS), None);
    let state = connect(&home.1, "claude-code", URL, Some("gw-sk-1")).unwrap();
    assert_eq!((state.state, state.managed), (State::Connected, true));
    let now: Value = serde_json::from_str(&home.claude()).unwrap();
    assert_eq!(now["env"], json!({ "ANTHROPIC_BASE_URL": URL, "FOO": "1", "ANTHROPIC_AUTH_TOKEN": "gw-sk-1" }));
    let state = disconnect(&home.1, "claude-code", URL, false).unwrap();
    assert_eq!((state.state, state.managed), (State::Elsewhere, false));
    assert_eq!(home.claude(), SETTINGS);
}

#[test]
fn codex_is_connected_and_put_back_with_its_comments() {
    let home = Home::new(None, Some(CODEX));
    connect(&home.1, "codex", URL, None).unwrap();
    let now = home.codex();
    for kept in ["# my settings", "# fast enough", "# work account", "[model_providers.corp]", "[mcp_servers.docs] # keep"] {
        assert!(now.contains(kept), "{kept} in {now}");
    }
    let doc: DocumentMut = now.parse().unwrap();
    assert_eq!((doc["model"].as_str(), doc["model_provider"].as_str()), (Some("auto"), Some("eay")));
    assert_eq!(doc["model_providers"]["eay"]["base_url"].as_str(), Some("http://127.0.0.1:20129/v1"));
    assert_eq!(disconnect(&home.1, "codex", URL, false).unwrap().state, State::NotConnected);
    assert_eq!(home.codex(), CODEX);
}

#[test]
fn antigravity_is_connected_and_put_back_as_it_was() {
    const BEFORE: &str = "{\n  \"userSettings\": {\"z\": 1, \"a\": 1.0},\n  \"plugins\": {}\n}\n";
    let home = Home::new(None, None);
    std::fs::create_dir_all(&home.1.antigravity).unwrap();
    let file = home.1.antigravity.join("config.json");
    std::fs::write(&file, BEFORE).unwrap();
    assert_eq!(connect(&home.1, "antigravity", URL, None).unwrap().state, State::Connected);
    let now: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(now["gateway"], json!({ "enabled": true, "url": URL, "wireProtocol": "openai", "apiKey": ANY_KEY }));
    // Switched off by hand: it uses the Google login again, so connecting has to turn it back on.
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("\"enabled\": true", "\"enabled\": false")).unwrap();
    assert_eq!(list(&home.1, URL)[2].state, State::NotConnected);
    assert_eq!(connect(&home.1, "antigravity", URL, Some("gw-sk-1")).unwrap().state, State::Connected);
    disconnect(&home.1, "antigravity", URL, true).unwrap();
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(after["userSettings"], json!({ "z": 1, "a": 1.0 }));
    // The first connect saw no gateway entry, so only the value set by hand stays behind.
    assert_eq!(after["gateway"], json!({ "enabled": false }));
    std::fs::write(&file, BEFORE).unwrap();
    connect(&home.1, "antigravity", URL, None).unwrap();
    disconnect(&home.1, "antigravity", URL, false).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), BEFORE);
}

#[test]
fn a_tool_without_a_config_file_gets_one_and_is_left_with_an_empty_one() {
    let home = Home::new(None, None);
    for tool in ["claude-code", "codex"] {
        assert_eq!(connect(&home.1, tool, URL, None).unwrap().state, State::Connected);
        assert_eq!(disconnect(&home.1, tool, URL, false).unwrap().state, State::NotConnected);
    }
    assert_eq!((home.claude().trim(), home.codex().trim()), ("{}", ""));
}

#[test]
fn connecting_again_changes_nothing_and_keeps_the_key() {
    let home = Home::new(Some(SETTINGS), Some(CODEX));
    for tool in ["claude-code", "codex"] {
        connect(&home.1, tool, URL, Some("gw-sk-1")).unwrap();
        let files = || {
            let backups = [home.1.claude.join("settings.eay-backup.json"), home.1.codex.join("config.eay-backup.json")];
            (home.claude(), home.codex(), backups.map(|b| std::fs::read_to_string(b).ok()))
        };
        let before = files();
        connect(&home.1, tool, "http://localhost:20129/", None).unwrap();
        // `localhost` is only another spelling, but it is what was asked for.
        connect(&home.1, tool, URL, None).unwrap();
        assert_eq!(files(), before);
    }
}

#[test]
fn a_new_address_and_key_keep_the_first_backup() {
    let home = Home::new(Some(SETTINGS), Some(CODEX));
    for tool in ["claude-code", "codex"] {
        connect(&home.1, tool, URL, None).unwrap();
        connect(&home.1, tool, "http://127.0.0.1:3000", Some("gw-sk-2")).unwrap();
        connect(&home.1, tool, "http://127.0.0.1:4000", None).unwrap();
    }
    assert!(home.claude().contains("gw-sk-2") && home.codex().contains("gw-sk-2"), "a moved gateway keeps its key");
    assert_eq!(list(&home.1, "http://127.0.0.1:4000").iter().filter(|t| t.state == State::Connected).count(), 2);
    for tool in ["claude-code", "codex"] {
        disconnect(&home.1, tool, URL, false).unwrap();
    }
    assert_eq!((home.claude(), home.codex()), (SETTINGS.to_string(), CODEX.to_string()));
}

#[test]
fn a_value_edited_since_is_only_replaced_by_force() {
    let home = Home::new(None, Some(CODEX));
    connect(&home.1, "codex", URL, None).unwrap();
    home.edit_codex("\"auto\"", "\"cc/auto\"");
    home.edit_codex("wire_api =", "request_max_retries = 9\nwire_api =");
    let before = home.codex();
    let Err(ConnectError::Edited(keys)) = disconnect(&home.1, "codex", URL, false) else { panic!("should stop") };
    assert_eq!(keys, ["model", "model_providers.eay.request_max_retries"]);
    assert_eq!(home.codex(), before);
    connect(&home.1, "codex", URL, None).unwrap();
    assert_eq!(home.codex(), before, "a gateway model the user picked stays");
    disconnect(&home.1, "codex", URL, true).unwrap();
    assert_eq!(home.codex(), CODEX);
}

#[test]
fn a_provider_set_up_by_hand_comes_back() {
    let by_hand = "model = \"auto\"\nmodel_provider = \"eay\"\n\n[model_providers.eay]\nname = \"eay-gateway\"\nbase_url = \"http://127.0.0.1:20129/v1\"\nwire_api = \"responses\"\nenv_key = \"EAY_GATEWAY_KEY\"\n";
    let home = Home::new(None, Some(by_hand));
    let state = connect(&home.1, "codex", URL, None).unwrap();
    assert_eq!((state.state, state.managed), (State::Connected, false));
    assert!(matches!(disconnect(&home.1, "codex", URL, false), Err(ConnectError::NotConnected(_))));
    assert_eq!(home.codex(), by_hand);
    connect(&home.1, "codex", URL, Some("gw-sk-1")).unwrap();
    assert!(!home.codex().contains("env_key"));
    disconnect(&home.1, "codex", URL, false).unwrap();
    assert_eq!(home.codex(), by_hand);
}

#[test]
fn a_broken_config_is_left_alone() {
    let home = Home::new(Some("{ // comment\n}"), Some("model = "));
    for (tool, error) in [("claude-code", "not valid JSON"), ("codex", "not valid TOML")] {
        assert!(connect(&home.1, tool, URL, None).unwrap_err().to_string().contains(error));
    }
    assert!(list(&home.1, URL)[..2].iter().all(|t| t.state == State::Unreadable && !t.managed));
    assert_eq!((home.claude().as_str(), home.codex().as_str()), ("{ // comment\n}", "model = "));
    let home = Home::new(Some(r#"{"env":"x"}"#), None);
    assert!(connect(&home.1, "claude-code", URL, None).is_err());
    assert_eq!(home.claude(), r#"{"env":"x"}"#);
}

#[test]
fn bad_addresses_and_unknown_tools_are_refused() {
    let home = Home::new(None, None);
    for url in ["", "127.0.0.1:20129", "http://", "file:///etc"] {
        assert!(matches!(connect(&home.1, "codex", url, None), Err(ConnectError::BadRequest(_))), "{url}");
    }
    assert!(matches!(connect(&home.1, "cursor", URL, None), Err(ConnectError::UnknownTool(_))));
}

#[cfg(unix)]
#[test]
fn links_and_file_modes_survive_and_new_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new(None, None);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let (real, link) = (home.0.path().join("dotfiles.json"), home.1.claude.join("settings.json"));
    std::fs::write(&real, SETTINGS).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    connect(&home.1, "claude-code", URL, None).unwrap();
    assert!(link.symlink_metadata().unwrap().is_symlink());
    assert_eq!((mode(&real), mode(&backup_path(&link))), (0o640, 0o600));
}
