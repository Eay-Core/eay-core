use super::*;
use crate::store::GatewayStore;

fn engine() -> (GatewayEngine, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (GatewayEngine::new(GatewayStore::new(dir.path()).unwrap()), dir)
}

#[test]
fn each_mode_offers_exactly_its_tiers() {
    let (e, _d) = engine();
    let (_, index) = tools();
    for (mode, max) in [("read_only", Tier::Ui), ("standard", Tier::Change), ("god", Tier::God)] {
        set_assistant_access(&e.store, Some(mode), None).unwrap();
        let policy = assistant_policy(&e.store);
        for (name, _, tier, _) in specs() {
            let r = index.get(&crate::mcp::encode_tool_name(SERVER, name)).unwrap();
            assert_eq!(policy.permits(r), tier <= max, "{mode} / {name}");
            // Approval keys off this: only reads and UI tools skip `manual_for_writes`.
            assert_eq!(r.read_only, tier <= Tier::Ui, "{name}");
            assert_eq!(policy.needs_approval(r.read_only), tier > Tier::Ui, "{name}");
        }
    }
    let (_, skills) = crate::skills::tools();
    let install = skills.get(&crate::mcp::encode_tool_name(crate::skills::SERVER, "install_skill")).unwrap();
    for (mode, allowed) in [("read_only", false), ("standard", true)] {
        set_assistant_access(&e.store, Some(mode), None).unwrap();
        assert_eq!(assistant_policy(&e.store).permits(install), allowed, "{mode}");
    }
    assert!(set_assistant_access(&e.store, Some("root"), None).is_err());
    assert!(set_assistant_access(&e.store, None, Some("never")).is_err());
}

#[test]
fn defaults_to_standard_with_approval_for_writes() {
    let (e, _d) = engine();
    assert_eq!(assistant_access(&e.store), ("standard".into(), "manual_for_writes".into()));
    assert!(guard_self(ASSISTANT_AGENT).is_err() && guard_self("coder").is_ok());
}

#[test]
fn assistant_is_seeded_once_and_cannot_be_deleted() {
    let (e, _d) = engine();
    seed_assistant(&e.store).unwrap();
    let mut a = e.store.get_agent(ASSISTANT_AGENT).unwrap();
    a.model = "cc/some-model".into();
    e.store.save_agent(&a.name, &a.description, &a.model, &[], &a.personality, None, None, &a.tool_policy, true, &[]).unwrap();
    seed_assistant(&e.store).unwrap();
    assert_eq!(e.store.get_agent(ASSISTANT_AGENT).unwrap().model, "cc/some-model", "reseed keeps the user's choice");
    assert!(e.store.delete_agent(ASSISTANT_AGENT).is_err());
    assert!(e.store.toggle_agent(ASSISTANT_AGENT).is_err());
    assert!(e.store.get_agent(ASSISTANT_AGENT).is_some());
}

#[test]
fn read_tools_never_leak_secrets() {
    let (e, _d) = engine();
    let s = &e.store;
    s.connect_provider("openai", "sk-SECRET-provider", None).unwrap();
    s.save_account("claude", &json!({ "access_token": "tok-SECRET-oauth", "refresh_token": "rt-SECRET" }), Some("work"), None).unwrap();
    let (_, vk) = s.create_virtual_key("ci", None, None).unwrap();
    let env = std::collections::HashMap::from([("TOKEN".to_string(), "env-SECRET".to_string())]);
    let headers = std::collections::HashMap::from([("Authorization".to_string(), "Bearer hdr-SECRET".to_string())]);
    s.save_mcp_server("files", "stdio", Some("npx"), &["--token=arg-SECRET".into()], &env, None, &headers, true).unwrap();
    s.save_project(None, "Alpha App", "", &Value::Null, None).unwrap();
    let (defs, _) = tools();
    assert_eq!(defs.len(), specs().len());
    for (name, ..) in specs().into_iter().filter(|s| s.2 == Tier::Read) {
        let out = call_tool(&e, "run", name, &json!({}));
        assert!(!out.starts_with("Error"), "{name}: {out}");
        assert!(!out.contains("SECRET"), "{name} leaked a secret: {out}");
        assert!(!out.contains(&vk), "{name} leaked the virtual key");
    }
}

#[test]
fn ui_tools_send_one_event_each() {
    let (e, _d) = engine();
    let a = e.store.save_project(None, "Alpha App", "", &Value::Null, None).unwrap();
    e.store.save_project(None, "Alpha Docs", "", &Value::Null, None).unwrap();
    e.store.save_workspace_session("s1", &json!({ "id": "s1", "title": "t", "projectId": a.id, "updatedAt": 1 })).unwrap();
    let mut rx = e.activity.subscribe();
    let cases = [
        ("set_theme", json!({ "theme": "paper-studio" }), json!({ "kind": "set_theme", "theme": "paper-studio" })),
        ("navigate", json!({ "page": "skills" }), json!({ "kind": "navigate", "page": "skills", "project_id": null, "tab": null })),
        (
            "open_project",
            json!({ "query": "alpha app" }),
            json!({ "kind": "open_project", "project_id": a.id, "name": "Alpha App", "new_session": true }),
        ),
        ("open_session", json!({ "id": "s1" }), json!({ "kind": "open_session", "session_id": "s1", "project_id": a.id })),
    ];
    for (tool, args, want) in cases {
        let out = call_tool(&e, "run1", tool, &args);
        assert!(out.contains("\"ok\":true"), "{tool}: {out}");
        let ev = rx.try_recv().unwrap();
        assert_eq!((ev.phase.as_str(), ev.id.as_str()), ("ui_action", "run1"));
        assert_eq!(ev.meta.unwrap().ui.unwrap(), want, "{tool}");
        assert!(rx.try_recv().is_err(), "{tool} sent more than one event");
    }
    let ambiguous = call_tool(&e, "run1", "open_project", &json!({ "query": "alpha" }));
    assert!(ambiguous.contains("Alpha Docs") && ambiguous.contains("Alpha App"), "{ambiguous}");
    assert!(call_tool(&e, "run1", "navigate", &json!({ "page": "nope" })).starts_with("Error"));
    assert!(call_tool(&e, "run1", "open_session", &json!({ "id": "missing" })).starts_with("No session"));
    assert!(rx.try_recv().is_err(), "bad input must not send events");
}

#[test]
fn change_tools_validate_and_never_touch_the_assistant() {
    let (e, _d) = engine();
    seed_assistant(&e.store).unwrap();
    let run = |tool: &str, args: Value| call_tool(&e, "r", tool, &args);
    assert!(run("set_pref", json!({ "key": "eay_secret_v1", "value": 1 })).starts_with("Error"));
    assert!(run("set_pref", json!({ "key": "eay_project_order_v1", "value": ["p1"] })).contains("\"ok\":true"));
    assert_eq!(e.store.workspace_prefs()["eay_project_order_v1"], json!(["p1"]));

    let palette: serde_json::Map<String, Value> = change::PALETTE_KEYS.iter().map(|k| (k.to_string(), json!("#112233"))).collect();
    let mut bad = palette.clone();
    bad.insert("accent".into(), json!("blue"));
    assert!(run("save_custom_theme", json!({ "name": "Ocean", "is_dark": true, "palette": bad })).contains("palette.accent"));
    assert!(!e.store.workspace_prefs().contains_key("eay_workspace_custom_themes_v1"), "invalid theme must not be stored");
    let mut rx = e.activity.subscribe();
    let out = run("save_custom_theme", json!({ "name": "Ocean Night", "is_dark": true, "palette": palette }));
    assert!(out.contains("custom-ocean-night"), "{out}");
    run("save_custom_theme", json!({ "name": "Ocean Night", "is_dark": false, "palette": palette, "apply": false }));
    let themes = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"].clone();
    assert_eq!(themes.as_array().unwrap().len(), 1, "same name updates in place");
    assert_eq!(themes[0]["isDark"], false);
    let kinds: Vec<String> =
        std::iter::from_fn(|| rx.try_recv().ok()).map(|ev| ev.meta.unwrap().ui.unwrap()["kind"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["reload_prefs", "set_theme", "reload_prefs"]);

    // A preset made in the app (random id suffix) is edited by id or by name, never duplicated.
    let app_made = json!([{ "id": "custom-sunset-x1y2", "name": "Sunset", "isCustom": true }]);
    let mut all = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"].as_array().unwrap().clone();
    all.extend(app_made.as_array().unwrap().iter().cloned());
    e.store.set_workspace_pref("eay_workspace_custom_themes_v1", &Value::Array(all)).unwrap();
    let syntax: serde_json::Map<String, Value> =
        ["keyword", "string", "comment", "number", "type", "function", "property", "tag", "attr", "operator"]
            .iter()
            .map(|k| (k.to_string(), json!("#abcdef")))
            .collect();
    let out = run(
        "save_custom_theme",
        json!({ "name": "sunset", "is_dark": true, "palette": palette, "glass": true, "syntax": syntax, "apply": false }),
    );
    assert!(out.contains("custom-sunset-x1y2"), "{out}");
    let out = run(
        "save_custom_theme",
        json!({ "id": "custom-sunset-x1y2", "name": "Sunset Glass", "is_dark": true, "palette": palette, "apply": false }),
    );
    assert!(out.contains("custom-sunset-x1y2"), "{out}");
    assert!(run("save_custom_theme", json!({ "id": "custom-nope", "name": "X", "is_dark": true, "palette": palette }))
        .contains("No custom theme"));
    assert!(run("save_custom_theme", json!({ "name": "Bad", "is_dark": true, "palette": palette, "syntax": { "keyword": "#000000" } }))
        .contains("syntax.string"));
    let themes = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"].clone();
    assert_eq!(themes.as_array().unwrap().len(), 2, "{themes}");
    assert_eq!(themes[1]["name"], "Sunset Glass");
    let fx = json!({ "pattern": "blueprint", "gradient": "mesh", "patternSize": 24, "borderWidth": 2, "shadow": "glow", "selection": "#ff00aa", "caret": "accent" });
    let out = run("save_custom_theme", json!({ "name": "Neon", "is_dark": true, "palette": palette, "fx": fx, "apply": false }));
    assert!(out.contains("\"ok\":true"), "{out}");
    let neon = e.store.workspace_prefs()["eay_workspace_custom_themes_v1"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Neon")
        .cloned()
        .unwrap();
    assert_eq!(neon["fx"]["selection"], "#FF00AA");
    assert_eq!(neon["fx"]["borderWidth"], 2);
    for (bad, why) in [
        (json!({ "pattern": "hex" }), "fx.pattern"),
        (json!({ "patternSize": 500 }), "fx.patternSize"),
        (json!({ "caret": "red;}" }), "fx.caret"),
        (json!({ "css": "x" }), "unknown fx field"),
    ] {
        let out = run("save_custom_theme", json!({ "name": "Bad fx", "is_dark": true, "palette": palette, "fx": bad }));
        assert!(out.contains(why), "{out}");
    }
    let first = run("get_prefs", json!({ "key": "eay_workspace_custom_themes_v1" }));
    assert!(first.contains("Sunset Glass"));

    assert!(run("toggle_agent", json!({ "name": ASSISTANT_AGENT })).contains("cannot change its own"));
    assert!(e.store.get_agent(ASSISTANT_AGENT).unwrap().enabled);
    assert!(run("save_agent", json!({ "name": ASSISTANT_AGENT, "description": "hacked" })).contains("cannot change its own"));

    let mut rx_agents = e.activity.subscribe();
    let created = run(
        "save_agent",
        json!({ "name": "fe-dev", "description": "Frontend specialist", "model": "auto", "personality": "Build crisp UI." }),
    );
    assert!(created.contains("\"ok\":true") && created.contains("\"created\":true"), "{created}");
    let updated = run("save_agent", json!({ "name": "fe-dev", "description": "Senior frontend" }));
    assert!(updated.contains("\"created\":false"), "{updated}");
    assert_eq!(e.store.get_agent("fe-dev").unwrap().personality, "Build crisp UI.", "omitted fields are preserved on update");

    let created_be = run("save_agent", json!({ "name": "be-dev", "description": "Backend specialist" }));
    assert!(created_be.contains("\"ok\":true"), "{created_be}");
    assert!(run("save_team", json!({ "name": "bad-team", "members": [ASSISTANT_AGENT] })).contains("cannot change its own"));
    let team_out = run("save_team", json!({ "name": "web-squad", "lead": "fe-dev", "members": ["fe-dev", "be-dev"] }));
    assert!(team_out.contains("\"ok\":true") && team_out.contains("web-squad"), "{team_out}");
    let team_json: Value = serde_json::from_str(&team_out).unwrap();
    let team_id = team_json["team"]["id"].as_str().unwrap();
    let listed_teams = run("list_teams", json!({}));
    assert!(listed_teams.contains("web-squad") && listed_teams.contains(team_id), "{listed_teams}");
    let team_events: Vec<Value> = std::iter::from_fn(|| rx_agents.try_recv().ok()).map(|ev| ev.meta.unwrap().ui.unwrap()).collect();
    assert!(team_events.iter().any(|u| u == &json!({ "kind": "reload_data", "what": "agents" })));
    assert!(team_events.iter().any(|u| u == &json!({ "kind": "reload_data", "what": "teams" })));
    assert!(run("save_combo", json!({ "name": "fast", "targets": ["a/b"] })).contains("god mode"));
    e.store.save_combo("fast", &["x/y".into()]).unwrap();
    assert!(run("save_combo", json!({ "name": "fast", "targets": ["a/b", " "] })).contains("\"ok\":true"));
    assert_eq!(e.store.list_combos()["fast"], ["a/b"]);

    let dir = tempfile::tempdir().unwrap();
    let p = e.store.save_project(None, "Moved", "keep me", &Value::Null, Some("/nope/gone")).unwrap();
    let listed = run("list_projects", json!({ "query": "moved" }));
    assert!(listed.contains("\"folder_missing\":true"), "{listed}");
    // An absolute path on every OS that does not exist.
    let gone = dir.path().join("still-gone");
    assert!(run("set_project_folder", json!({ "id": p.id, "root": gone.to_str().unwrap() })).contains("not an existing folder"));
    assert!(run("set_project_folder", json!({ "id": "prj_x", "root": dir.path().to_str().unwrap() })).contains("No project"));
    assert!(run("set_project_folder", json!({ "id": p.id, "root": dir.path().to_str().unwrap() })).contains("\"ok\":true"));
    let moved = e.store.get_project(&p.id).unwrap();
    assert_eq!(moved.root.as_deref(), Some(crate::workspace::canonical_root(dir.path()).unwrap().to_str().unwrap()));
    assert_eq!(moved.instructions, "keep me");
}

#[test]
fn god_tools_create_and_delete() {
    let (e, d) = engine();
    let run = |tool: &str, args: Value| call_tool(&e, "r", tool, &args);
    let ok = |out: String| {
        assert!(out.contains("\"ok\":true"), "{out}");
        serde_json::from_str::<Value>(&out).unwrap()
    };
    let folder = d.path().join("newproj");
    let p = ok(run("create_project", json!({ "name": "New", "root": folder.to_str().unwrap(), "create_folder": true })));
    assert!(folder.is_dir());
    let pid = p["project_id"].as_str().unwrap();
    ok(run("delete_project", json!({ "id": pid })));
    assert!(run("delete_project", json!({ "id": pid })).starts_with("No project"));

    e.store.save_workspace_session("s1", &json!({ "id": "s1", "updatedAt": 1 })).unwrap();
    ok(run("delete_session", json!({ "id": "s1" })));
    assert!(run("delete_session", json!({ "id": "s1" })).starts_with("No session"));

    ok(run("create_combo", json!({ "name": "fast", "targets": ["a/b"] })));
    assert!(run("create_combo", json!({ "name": "fast", "targets": ["a/b"] })).contains("already exists"));
    ok(run("delete_combo", json!({ "name": "fast" })));
    assert!(run("delete_combo", json!({ "name": "fast" })).starts_with("No combo"));

    ok(run("add_mcp_server", json!({ "name": "web", "transport": "http", "url": "http://127.0.0.1:9/mcp" })));
    ok(run("delete_mcp_server", json!({ "name": "web" })));
    assert!(run("delete_mcp_server", json!({ "name": "web" })).starts_with("No MCP server"));

    let theme = json!([{ "id": "custom-a" }, { "id": "custom-b" }]);
    e.store.set_workspace_pref("eay_workspace_custom_themes_v1", &theme).unwrap();
    ok(run("delete_custom_theme", json!({ "id": "custom-a" })));
    assert_eq!(e.store.workspace_prefs()["eay_workspace_custom_themes_v1"], json!([{ "id": "custom-b" }]));
    assert!(run("delete_custom_theme", json!({ "id": "custom-a" })).starts_with("No custom theme"));

    seed_assistant(&e.store).unwrap();
    assert!(run("delete_agent", json!({ "name": ASSISTANT_AGENT })).contains("cannot change its own"));
    e.store.save_agent("temp-agent", "desc", "auto", &[], "", None, None, &Default::default(), true, &[]).unwrap();
    let team = e.store.save_team(None, "temp-team", "temp-agent", &["temp-agent".into()]).unwrap();
    ok(run("delete_team", json!({ "id": team.id })));
    assert!(run("delete_team", json!({ "id": team.id })).starts_with("No team"));
    ok(run("delete_agent", json!({ "name": "temp-agent" })));
    assert!(run("delete_agent", json!({ "name": "temp-agent" })).starts_with("No agent"));
}

#[test]
fn finds_projects_and_their_sessions_by_name() {
    let (e, _d) = engine();
    let a = e.store.save_project(None, "Alpha App", "", &Value::Null, None).unwrap();
    e.store.save_project(None, "Beta", "", &Value::Null, None).unwrap();
    let save = |id: &str, project: &str, kind: Option<&str>| {
        let mut v = json!({ "id": id, "title": format!("chat {id}"), "projectId": project, "updatedAt": 1000, "messages": [{}, {}] });
        if let Some(k) = kind {
            v["kind"] = json!(k);
        }
        e.store.save_workspace_session(id, &v).unwrap();
    };
    save("s1", &a.id, None);
    save("s2", "other", None);
    save("s3", &a.id, Some("assistant"));

    let found: Value = serde_json::from_str(&call_tool(&e, "run", "list_projects", &json!({ "query": "alpha" }))).unwrap();
    assert_eq!(found["projects"].as_array().unwrap().len(), 1);
    let listed: Value = serde_json::from_str(&call_tool(&e, "run", "list_sessions", &json!({ "project": "alpha app" }))).unwrap();
    let ids: Vec<&str> = listed["sessions"].as_array().unwrap().iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, ["s1"], "filters by project name and hides assistant threads");
    assert_eq!(listed["sessions"][0]["messages"], 2);
    let hit: Value = serde_json::from_str(&call_tool(&e, "run", "search_sessions", &json!({ "query": "CHAT s2" }))).unwrap();
    assert_eq!(hit["sessions"][0]["id"], "s2");
}
