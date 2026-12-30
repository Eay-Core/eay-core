//! Engine-level unit tests: routing plans, sessions, delegation, policies, skills.

use super::delegation::{delegate_report, message_text};
use super::routing::{blocked_reason, cooldown_for, filter_multimodal_targets};
use super::*;
use crate::providers::Target;
use crate::store::UsageEntry;
use crate::translate::MediaRequirements;

fn engine() -> (GatewayEngine, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (GatewayEngine::new(GatewayStore::new(dir.path()).unwrap()), dir)
}

fn ids(ts: &[Target]) -> Vec<String> {
    ts.iter().map(Target::public).collect()
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_tools_list_is_cached_until_the_server_changes() {
    let (e, dir) = engine();
    let log = dir.path().join("spawns");
    // Fake stdio MCP server: logs each spawn, answers initialize (id 1) and tools/list (id 2).
    let script = format!(
        "echo x >> {}; read a; echo '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'; read b; read c; \
             echo '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{\"tools\":[{{\"name\":\"ping\"}}]}}}}'",
        log.display()
    );
    let mut srv = crate::store::McpServerRecord {
        name: "fake".into(),
        transport: "stdio".into(),
        command: Some("sh".into()),
        args: vec!["-c".into(), script],
        env: Default::default(),
        url: None,
        headers: Default::default(),
        account_label: None,
        enabled: true,
        updated_at: 1.0,
    };
    let spawns = || std::fs::read_to_string(&log).unwrap_or_default().lines().count();

    let (tools, _) = e.mcp_tools_cached(&srv).await;
    assert_eq!(tools[0]["function"]["name"], "mcp__fake__ping");
    e.mcp_tools_cached(&srv).await;
    assert_eq!(spawns(), 1);

    srv.updated_at = 2.0;
    e.mcp_tools_cached(&srv).await;
    assert_eq!(spawns(), 2);
}

#[test]
fn sessions_are_namespaced_per_key() {
    let (e, _d) = engine();
    let (ka, _) = e.store.create_virtual_key("a", None, None).unwrap();
    let (kb, _) = e.store.create_virtual_key("b", None, None).unwrap();
    let sa = session_storage_id(Some(&ka), "s1");
    assert_ne!(sa, session_storage_id(Some(&kb), "s1"));
    assert_ne!(sa, session_storage_id(None, "s1"));
    e.store.save_session_messages(&sa, &[json!({"role":"user","content":"secret"})]).unwrap();
    assert!(e.store.get_session_messages(&session_storage_id(Some(&kb), "s1")).is_empty());
    assert!(e.store.get_session_messages(&session_storage_id(None, "s1")).is_empty());
}

mod subagents {
    use super::*;

    #[tokio::test]
    async fn a_failed_run_is_saved_and_joinable() {
        let (e, _d) = engine();
        let run = e.spawn_subagent(None, "r".into(), "auto".into(), "hi".into(), None, Some("parent_1".into()), ChatOptions::default());
        assert_eq!(run.parent_id.as_deref(), Some("parent_1"));
        let done = e.activity.wait_run(&run.id, std::time::Duration::from_secs(5)).await.unwrap();
        assert_eq!(done.phase, "failed"); // nothing is connected
        assert!(e.store.list_subagent_runs(10).iter().any(|r| r.id == run.id));

        // History comes back after a "restart".
        let e2 = GatewayEngine::new(GatewayStore::new(_d.path()).unwrap());
        e2.restore_subagent_history();
        assert_eq!(e2.activity.get_run(&run.id).unwrap().phase, "failed");
    }

    #[tokio::test]
    async fn cancelling_stops_a_queued_run() {
        let (e, _d) = engine();
        // Hold every slot so the run cannot start.
        let _held = e.activity.slots.clone().acquire_many_owned(activity::MAX_CONCURRENT_SUBAGENTS as u32).await.unwrap();
        let run = e.spawn_subagent(None, "r".into(), "auto".into(), "hi".into(), None, None, ChatOptions::default());
        assert!(e.activity.cancel_run(&run.id));
        assert_eq!(e.activity.get_run(&run.id).unwrap().phase, "cancelled");
        assert!(!e.activity.cancel_run(&run.id), "second cancel is a no-op");
    }

    #[tokio::test]
    async fn cancelling_a_parent_stops_its_children() {
        let (e, _d) = engine();
        let _held = e.activity.slots.clone().acquire_many_owned(activity::MAX_CONCURRENT_SUBAGENTS as u32).await.unwrap();
        let parent = e.spawn_subagent(None, "lead".into(), "auto".into(), "hi".into(), None, None, ChatOptions::default());
        let child =
            e.spawn_subagent(None, "worker".into(), "auto".into(), "hi".into(), None, Some(parent.id.clone()), ChatOptions::default());
        assert!(e.cancel_subagent(&parent.id));
        assert_eq!(e.activity.get_run(&parent.id).unwrap().phase, "cancelled");
        assert_eq!(e.activity.get_run(&child.id).unwrap().phase, "cancelled");
        let saved = e.store.list_subagent_runs(10);
        assert!(saved.iter().any(|r| r.id == child.id && r.phase == "cancelled"));
    }

    #[tokio::test]
    async fn waiting_times_out_on_a_running_job() {
        let (e, _d) = engine();
        let _held = e.activity.slots.clone().acquire_many_owned(activity::MAX_CONCURRENT_SUBAGENTS as u32).await.unwrap();
        let run = e.spawn_subagent(None, "r".into(), "auto".into(), "hi".into(), None, None, ChatOptions::default());
        let r = e.activity.wait_run(&run.id, std::time::Duration::from_millis(100)).await.unwrap();
        assert!(!r.is_finished());
    }
}

#[test]
fn concurrent_slots_are_capped_and_freed_on_drop() {
    let (e, _d) = engine();
    let (mut k, _) = e.store.create_virtual_key("k", None, None).unwrap();
    k.max_concurrent = Some(2);
    let a = e.try_acquire_inflight(&k).unwrap();
    let _b = e.try_acquire_inflight(&k).unwrap();
    assert!(e.try_acquire_inflight(&k).is_none());
    drop(a);
    assert!(e.try_acquire_inflight(&k).is_some());
    k.max_concurrent = None;
    assert!((0..10).all(|_| e.try_acquire_inflight(&k).map(std::mem::forget).is_some()));
}

#[test]
fn rate_limit_counts_admitted_requests_not_attempts() {
    let (e, _d) = engine();
    let (k, _) = e.store.create_virtual_key("k", None, Some(2)).unwrap();
    assert!(e.admit_rate(Some(&k)).is_ok());
    // Failed upstream attempts are logged as usage rows but must not use up the limit.
    for _ in 0..5 {
        e.store.record_usage(&UsageEntry {
            key_id: Some(&k.id),
            key_name: Some("k"),
            provider: Some("openai"),
            account_id: None,
            model: Some("m"),
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            cache_write_tokens: (0, 0),
            duration_ms: 1,
            status: "error",
            status_code: 429,
            error: None,
            streaming: false,
            agent: None,
            team: None,
            project: None,
            source: None,
            app: None,
            cortex: None,
            run: None,
            saved_chars: 0,
        });
    }
    assert!(e.admit_rate(Some(&k)).is_ok());
    assert_eq!(e.admit_rate(Some(&k)).unwrap_err().status(), 429);
    assert!(e.admit_rate(None).is_ok());
}

#[test]
fn rate_limit_window_survives_store_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (k, _) = {
        let store = GatewayStore::new(dir.path()).unwrap();
        let e = GatewayEngine::new(store);
        let (k, _) = e.store.create_virtual_key("k", None, Some(2)).unwrap();
        assert!(e.admit_rate(Some(&k)).is_ok());
        assert!(e.admit_rate(Some(&k)).is_ok());
        (k, ())
    };
    let e = GatewayEngine::new(GatewayStore::new(dir.path()).unwrap());
    assert_eq!(e.admit_rate(Some(&k)).unwrap_err().status(), 429, "hits must survive reopen");
}

#[test]
fn a_child_policy_is_at_least_as_strict_as_every_parent_policy() {
    use crate::mcp::{McpToolRef, ToolPolicy};
    let agent = ToolPolicy { allow: Some(vec!["fs/*".into(), "github/*".into()]), max_subagents: Some(5), ..Default::default() };
    let key = ToolPolicy {
        mode: Some("read_only".into()),
        deny: vec!["secret".into()],
        approval: Some("manual_for_writes".into()),
        allow: Some(vec!["fs/*".into()]),
        max_subagents: Some(2),
    };
    let child = combine_policies(&[&agent, &key]);
    assert_eq!(child.mode.as_deref(), Some("read_only"));
    assert_eq!(child.approval.as_deref(), Some("manual_for_writes"));
    assert_eq!(child.allow, Some(vec!["fs/*".to_string()]), "allow lists intersect");
    assert_eq!(child.deny, ["secret"]);
    assert_eq!(child.max_subagents, Some(2));
    // Whatever the parents forbid, the child forbids.
    let gh = McpToolRef { server: "github".into(), tool: "x".into(), read_only: true };
    assert!(!key.permits(&gh) && !child.permits(&gh));
    assert_eq!(combine_policies(&[&ToolPolicy::default()]), ToolPolicy::default());
}

#[test]
fn a_saved_agent_does_not_inherit_a_budget_it_did_not_set() {
    use crate::mcp::ToolPolicy;
    let parent = ToolPolicy { max_subagents: Some(5), ..Default::default() };
    let quiet = ToolPolicy::default();
    let off = ToolPolicy { max_subagents: Some(0), ..Default::default() };
    // A specialist with no budget stays quiet, even when the lead may delegate.
    assert_eq!(delegation_limit(0, &quiet, &quiet, Some(&parent), true), 0);
    assert_eq!(delegation_limit(0, &off, &quiet, Some(&parent), true), 0);
    // It may lower the parent's budget, never raise it.
    let capped = ToolPolicy { max_subagents: Some(2), ..Default::default() };
    let greedy = ToolPolicy { max_subagents: Some(9), ..Default::default() };
    assert_eq!(delegation_limit(0, &capped, &quiet, Some(&parent), true), 2);
    assert_eq!(delegation_limit(0, &greedy, &quiet, Some(&parent), true), 5);
    // A generic helper inherits, so one worker can split work further.
    assert_eq!(delegation_limit(1, &quiet, &quiet, Some(&parent), false), 5);
    // An explicit 0 on the key stops that too.
    assert_eq!(delegation_limit(1, &quiet, &off, Some(&parent), false), 0);
    assert_eq!(delegation_limit(MAX_DELEGATE_DEPTH, &capped, &quiet, Some(&parent), false), 0);
    assert_eq!(delegation_limit(0, &parent, &quiet, None, true), 5);
}

#[test]
fn an_agents_mcp_list_is_kept_and_only_merged_when_local_mcp_is_allowed() {
    use crate::mcp::ToolPolicy;
    let (e, _d) = engine();
    let saved = e
        .store
        .save_agent(
            "tester",
            "Writes tests",
            "auto",
            &[],
            "",
            None,
            None,
            &ToolPolicy::default(),
            true,
            &["filesystem".into(), "filesystem".into()],
        )
        .unwrap();
    assert_eq!(saved.mcp, ["filesystem"]);
    assert_eq!(e.store.get_agent("tester").unwrap().mcp, ["filesystem"]);
    assert!(e.store.save_agent("bad", "", "auto", &[], "", None, None, &ToolPolicy::default(), true, &["no spaces".into()]).is_err());
    assert_eq!(merge_mcp(&[], &["filesystem".into()], true), ["filesystem"]);
    assert_eq!(merge_mcp(&["github".into()], &["filesystem".into()], true), ["github", "filesystem"]);
    assert!(merge_mcp(&[], &["filesystem".into()], false).is_empty());
}

#[test]
fn a_team_thread_stays_inside_one_run() {
    let (e, _d) = engine();
    let hub = &e.activity;
    hub.create_run_with("req_1".into(), None, "lead".into(), "auto".into(), None, None);
    hub.create_run_with("sub_a".into(), None, "a".into(), "auto".into(), Some("req_1".into()), None);
    hub.create_run_with("sub_b".into(), None, "b".into(), "auto".into(), Some("sub_a".into()), None);
    assert_eq!(hub.team_root("sub_b"), "req_1");
    assert_eq!(hub.team_post("req_1", "lead", ""), "(no notes yet)");
    let thread = hub.team_post("req_1", "Worker a", "the bug is in auth.rs");
    assert!(thread.contains("[Worker a] the bug is in auth.rs"), "{thread}");
    assert_eq!(hub.team_post("req_other", "", ""), "(no notes yet)");
}

#[test]
fn message_text_reads_a_string_or_text_parts() {
    assert_eq!(message_text(&json!({"choices":[{"message":{"content":"hi"}}]})), "hi");
    let parts = json!({"choices":[{"message":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}}]});
    assert_eq!(message_text(&parts), "ab");
    assert_eq!(delegate_report("Worker a", None, "done"), "[Worker a]\ndone");
    assert_eq!(delegate_report("Worker c", Some("tester"), "done"), "[Worker c · tester]\ndone");
}

#[test]
fn a_saved_team_is_a_roster_and_each_session_keeps_its_own_chat() {
    use crate::mcp::ToolPolicy;
    let (e, _d) = engine();
    let quiet = ToolPolicy::default();
    for name in ["lead", "frontend", "outsider"] {
        e.store.save_agent(name, "", "auto", &[], "", None, None, &quiet, true, &[]).unwrap();
    }
    assert!(e.store.save_team(None, "app", "", &["nope".into()]).is_err());
    let team = e.store.save_team(None, "app", "frontend", &["lead".into(), "frontend".into(), "lead".into()]).unwrap();
    assert!(team.id.starts_with("tm_"), "{}", team.id);
    assert_eq!(team.lead, "frontend");
    assert_eq!(team.members, ["lead", "frontend"]);
    let renamed = e.store.save_team(Some(&team.id), "renamed", "frontend", &team.members).unwrap();
    assert_eq!(renamed.id, team.id);
    let other = e.store.save_team(None, "renamed", "lead", &["lead".into()]).unwrap();
    assert_ne!(other.id, team.id, "two teams may share a label");

    e.store.set_session_team("local:s1", &team.id).unwrap();
    e.store.set_session_team("local:s2", &team.id).unwrap();
    e.store.save_session_messages("local:s1", &[json!({"role":"user","content":"one"})]).unwrap();
    e.store.save_session_messages("local:s2", &[json!({"role":"user","content":"two"})]).unwrap();
    assert_eq!(e.store.session_team("local:s1").as_deref(), Some(team.id.as_str()));
    assert_eq!(e.store.session_team("local:s2").as_deref(), Some(team.id.as_str()));
    assert_eq!(e.store.get_session_messages("local:s1")[0]["content"], "one");
    assert_eq!(e.store.get_session_messages("local:s2")[0]["content"], "two");
    assert!(e.store.delete_session("local:s1").unwrap());
    assert_eq!(e.lookup_team(&team.id).unwrap().name, "renamed", "forgetting a session does not delete the roster");
    assert!(e.lookup_team("renamed").is_err(), "a shared label is not an address");
    assert!(e.store.session_team("local:s1").is_none());

    let all = [("lead".into(), String::new()), ("frontend".into(), String::new()), ("outsider".into(), String::new())];
    assert_eq!(roster_agents(&all, "lead", Some(&team.members)), vec![("frontend".into(), String::new())]);
    assert_eq!(roster_agents(&all, "lead", None).len(), 2);
}

#[tokio::test]
async fn an_unanswered_approval_counts_as_denied() {
    let (e, _d) = engine();
    let approved = e.activity.request_approval_for("r", None, None, "t", json!({}), std::time::Duration::from_millis(50)).await;
    assert!(!approved);
    assert!(e.activity.list_approvals().is_empty(), "expired approvals are removed");
}

#[test]
fn the_run_tree_nests_by_parent_and_treats_unknown_parents_as_roots() {
    let (e, _d) = engine();
    let h = &e.activity;
    h.create_run_with("a".into(), None, "lead".into(), "auto".into(), Some("req_1".into()), None);
    h.create_run_with("b".into(), None, "child 1".into(), "auto".into(), Some("a".into()), None);
    h.create_run_with("c".into(), None, "child 2".into(), "auto".into(), Some("a".into()), None);
    h.create_run_with("d".into(), None, "grandchild".into(), "auto".into(), Some("b".into()), None);
    h.create_run_with("z".into(), None, "other".into(), "auto".into(), None, None);
    let tree = h.run_tree();
    assert_eq!(tree.len(), 2, "a (parent is a request) and z are roots");
    let a = tree.iter().find(|n| n["id"] == "a").unwrap();
    let kids: Vec<&str> = a["children"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(kids, ["b", "c"], "children in start order");
    assert_eq!(a["children"][0]["children"][0]["id"], "d");
}

/// OpenAI (with one custom model) and DeepSeek connected by API key.
fn two_apikey_providers() -> (GatewayEngine, tempfile::TempDir) {
    let (e, d) = engine();
    e.store.save_provider_key("openai", "sk-1").unwrap();
    e.store.save_provider_key("deepseek", "sk-2").unwrap();
    e.store.add_provider_model("openai", "my-model").unwrap();
    (e, d)
}

mod resolve_targets {
    use super::*;

    #[test]
    fn auto_tries_two_models_per_apikey_provider_by_default() {
        let (e, _d) = two_apikey_providers();
        assert_eq!(e.resolve_targets("auto").len(), 4);
    }

    #[test]
    fn auto_puts_a_providers_custom_models_first() {
        let (e, _d) = two_apikey_providers();
        assert_eq!(ids(&e.resolve_targets("auto"))[0], "oa/my-model");
    }

    #[test]
    fn auto_follows_the_saved_provider_priority() {
        let (e, _d) = two_apikey_providers();
        e.store.set_setting("provider_priority", r#"["deepseek","openai"]"#).unwrap();
        let order = ids(&e.resolve_targets("auto"));
        assert!(order[0].starts_with("ds/") && order[2].starts_with("oa/"), "{order:?}");
    }

    #[test]
    fn auto_skips_embedding_and_search_providers() {
        let (e, _d) = two_apikey_providers();
        e.store.save_provider_key("voyage-ai", "k").unwrap();
        e.store.save_provider_key("tavily", "k").unwrap();
        let t = ids(&e.resolve_targets("auto"));
        assert!(t.iter().all(|m| m.starts_with("oa/") || m.starts_with("ds/")), "{t:?}");
    }

    #[test]
    fn provider_auto_and_auto_provider_are_the_same() {
        let (e, _d) = two_apikey_providers();
        assert_eq!(ids(&e.resolve_targets("oa/auto")), ids(&e.resolve_targets("auto/oa")));
    }

    #[test]
    fn provider_auto_stays_within_that_provider() {
        let (e, _d) = two_apikey_providers();
        let t = ids(&e.resolve_targets("ds/auto"));
        assert!(t.iter().all(|m| m.starts_with("ds/")), "{t:?}");
    }

    #[test]
    fn auto_uses_the_real_models_of_the_custom_provider_never_its_placeholder() {
        let (e, _d) = engine();
        e.store.connect_provider("custom", "", Some("http://127.0.0.1:1/v1")).unwrap();
        assert!(e.resolve_targets("auto").is_empty(), "nothing synced or added yet");
        e.store.set_synced_models("custom", &["alpha".into()]).unwrap();
        assert_eq!(ids(&e.resolve_targets("auto")), ["custom/alpha"]);
        e.store.add_provider_model("custom", "mine").unwrap();
        assert_eq!(ids(&e.resolve_targets("custom/auto")), ["custom/mine", "custom/alpha"]);
    }

    #[test]
    fn auto_uses_synced_models_of_a_provider_without_built_in_ones() {
        let (e, _d) = engine();
        e.store.save_provider_key("bai", "k").unwrap();
        e.store.set_synced_models("bai", &["live-1".into()]).unwrap();
        assert_eq!(ids(&e.resolve_targets("auto")), ["bai/live-1"]);
    }

    #[test]
    fn an_unknown_combo_resolves_to_nothing() {
        let (e, _d) = engine();
        assert!(e.resolve_targets("auto/missing-combo").is_empty());
    }

    #[test]
    fn a_combo_keeps_its_explicit_models_first() {
        let (e, _d) = engine();
        e.store.save_provider_key("deepseek", "sk").unwrap();
        e.store.save_combo("mix", &["oa/gpt-4o".into(), "ds/auto".into()]).unwrap();
        assert_eq!(ids(&e.resolve_targets("auto/mix"))[0], "oa/gpt-4o");
    }

    #[test]
    fn a_combo_drops_duplicate_targets() {
        let (e, _d) = engine();
        e.store.save_provider_key("deepseek", "sk").unwrap();
        e.store.save_combo("mix", &["oa/gpt-4o".into(), "ds/auto".into(), "oa/gpt-4o".into()]).unwrap();
        let t = ids(&e.resolve_targets("auto/mix"));
        assert!(t[1..].iter().all(|m| m.starts_with("ds/")), "{t:?}");
    }
}

mod auto_model_ids {
    use super::*;

    #[test]
    fn lists_saved_combos() {
        let (e, _d) = engine();
        e.store.save_combo("mix", &["oa/gpt-4o".into()]).unwrap();
        assert!(e.auto_model_ids().contains(&"auto/mix".to_string()));
    }
}

mod plan_attempts {
    use super::*;

    /// Two Codex accounts, reordered so B comes before A. Returns (engine, dir, a, b).
    fn two_accounts() -> (GatewayEngine, tempfile::TempDir, String, String) {
        let (e, d) = engine();
        let a = e.store.save_account("codex", &json!({"access_token":"a","plan":"plus"}), Some("A"), None).unwrap();
        let b = e.store.save_account("codex", &json!({"access_token":"b","plan":"plus"}), Some("B"), None).unwrap();
        e.store.reorder_accounts("codex", &[b.clone(), a.clone()]).unwrap();
        (e, d, a, b)
    }

    /// (model, account id) for each planned attempt over models m1, m2.
    fn plan(e: &GatewayEngine) -> Vec<(String, String)> {
        let t = |m: &str| Target { provider: "codex".into(), model: m.into(), kind: "oauth".into() };
        let s = e.store.get_gateway_settings();
        e.plan_attempts(&[t("m1"), t("m2")], &s).into_iter().map(|(t, a)| (t.model, a.unwrap().id)).collect()
    }

    fn pair(m: &str, id: &str) -> (String, String) {
        (m.to_string(), id.to_string())
    }

    #[test]
    fn model_first_tries_every_account_in_user_order_before_the_next_model() {
        let (e, _d, a, b) = two_accounts();
        assert_eq!(plan(&e), vec![pair("m1", &b), pair("m1", &a), pair("m2", &b), pair("m2", &a)]);
    }

    #[test]
    fn account_first_tries_every_model_before_the_next_account() {
        let (e, _d, a, b) = two_accounts();
        e.store.set_setting("fallback_order", "account_first").unwrap();
        assert_eq!(plan(&e), vec![pair("m1", &b), pair("m2", &b), pair("m1", &a), pair("m2", &a)]);
    }

    #[test]
    fn a_cooling_account_is_tried_last() {
        let (e, _d, a, b) = two_accounts();
        e.store.cool_down(&b, 60);
        assert_eq!(plan(&e)[0].1, a);
    }

    #[test]
    fn a_blocked_account_is_tried_last_until_it_is_resumed() {
        let (e, _d, a, b) = two_accounts();
        e.store.block(&b, 60, "disabled");
        assert_eq!(plan(&e)[0].1, a);
        assert_eq!(e.store.blocked_reason(&b).as_deref(), Some("disabled"));
        e.store.set_account_enabled("codex", &b, Some(true)).unwrap();
        assert_eq!(plan(&e)[0].1, b);
        assert_eq!(e.store.blocked_reason(&b), None);
    }

    #[test]
    fn round_robin_starts_consecutive_requests_on_different_accounts() {
        let (e, _d, _a, _b) = two_accounts();
        e.store.set_setting("routing_strategy", "round_robin").unwrap();
        assert_ne!(plan(&e)[0].1, plan(&e)[0].1);
    }

    #[test]
    fn an_apikey_provider_tries_its_main_key_then_extra_keys() {
        let (e, _d) = engine();
        e.store.save_provider_key("deepseek", "sk-main").unwrap();
        let extra = e.store.save_account("deepseek", &json!({"api_key":"sk-2"}), Some("Key …sk-2"), None).unwrap();
        let t = Target { provider: "deepseek".into(), model: "m".into(), kind: "apikey".into() };
        let s = e.store.get_gateway_settings();
        let plan: Vec<Option<String>> = e.plan_attempts(&[t], &s).into_iter().map(|(_, a)| a.map(|a| a.id)).collect();
        assert_eq!(plan, vec![None, Some(extra)]);
    }

    #[test]
    fn fill_first_sticks_to_the_last_account_that_worked() {
        let (e, _d, a, _b) = two_accounts();
        e.store.set_setting("routing_strategy", "fill_first").unwrap();
        e.sticky.lock().insert("codex".into(), a.clone());
        assert_eq!(plan(&e)[0].1, a);
    }
}

mod cooldown_for {
    use super::*;

    #[test]
    fn a_429_cools_for_the_default_time() {
        assert_eq!(cooldown_for(429, None, "", 60), Some(60));
    }

    #[test]
    fn retry_after_overrides_the_default() {
        assert_eq!(cooldown_for(429, Some(5), "", 60), Some(5));
    }

    #[test]
    fn a_usage_limit_body_uses_its_reset_time() {
        assert_eq!(cooldown_for(400, None, r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":900}}"#, 60), Some(900));
    }

    #[test]
    fn server_errors_do_not_cool_down() {
        assert_eq!(cooldown_for(500, None, "internal", 60), None);
    }

    #[test]
    fn unsupported_model_errors_do_not_cool_down() {
        assert_eq!(cooldown_for(404, None, "model not supported", 60), None);
    }

    #[test]
    fn a_zero_default_disables_cooldown_without_a_hint() {
        assert_eq!(cooldown_for(429, None, "", 0), None);
    }
}

mod blocked_reason {
    use super::*;

    #[test]
    fn accounts_only_their_owner_can_fix_are_blocked() {
        for (status, body, reason) in [
            (400, r#"{"error":"not enough credits","errorCode":50110}"#, "not enough credits"),
            (
                402,
                r#"{"error":{"code":"insufficient_credits","message":"Insufficient balance. Your balance is $0.00"}}"#,
                "Insufficient balance. Your balance is $0.00",
            ),
            (
                403,
                r#"{"error":{"message":"This service has been disabled in this account for violation of Terms of Service."}}"#,
                "This service has been disabled in this account for violation of Terms of Service.",
            ),
            (400, r#"{"message":"This version of Kiro is no longer supported."}"#, "This version of Kiro is no longer supported."),
        ] {
            assert_eq!(blocked_reason(status, body).as_deref(), Some(reason));
        }
    }

    #[test]
    fn errors_about_one_model_or_request_do_not_block_the_account() {
        for (status, body) in [
            (404, r#"{"message":"This model is no longer supported"}"#),
            (
                404,
                r#"{"message":"Model 'x' requires available credits. Your account balance is too low to use paid models","code":"insufficient_credits_for_paid_model"}"#,
            ),
            (402, r#"{"error":{"message":"This request requires more credits, or fewer max_tokens."}}"#),
            (429, "rate limit"),
            (500, "insufficient balance"),
        ] {
            assert_eq!(blocked_reason(status, body), None, "{body}");
        }
    }
}

mod multimodal_routing {
    use super::*;

    fn t(provider: &str, model: &str) -> Target {
        Target { provider: provider.into(), model: model.into(), kind: "apikey".into() }
    }

    #[test]
    fn image_requests_skip_text_only_providers_when_vision_is_available() {
        let mut targets = vec![t("deepseek", "deepseek-chat"), t("kiro", "claude-sonnet"), t("claude", "claude-sonnet-4-5")];
        filter_multimodal_targets(&mut targets, MediaRequirements { has_image: true, ..Default::default() });
        assert_eq!(targets, vec![t("claude", "claude-sonnet-4-5")]);
    }

    #[test]
    fn video_requests_route_to_gemini() {
        let mut targets = vec![t("deepseek", "deepseek-chat"), t("claude", "claude-sonnet-4-5"), t("antigravity", "gemini-2.5-pro")];
        filter_multimodal_targets(&mut targets, MediaRequirements { has_video: true, ..Default::default() });
        assert_eq!(targets, vec![t("antigravity", "gemini-2.5-pro")]);
    }

    #[test]
    fn keeps_original_targets_if_none_match() {
        let mut targets = vec![t("deepseek", "deepseek-chat"), t("kiro", "claude-sonnet")];
        let orig = targets.clone();
        filter_multimodal_targets(&mut targets, MediaRequirements { has_video: true, ..Default::default() });
        assert_eq!(targets, orig);
    }
}

mod skills {
    use super::*;

    #[test]
    fn splits_model_and_plus_skills() {
        let (model, skills) = split_model_and_skills("auto+rust-expert+concise");
        assert_eq!(model, "auto");
        assert_eq!(skills, vec!["rust-expert", "concise"]);
    }

    #[test]
    fn injects_enabled_skills_and_skips_disabled_or_missing() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::new(dir.path()).unwrap();
        store.save_skill("rust", "Rust rules", "Use idiomatic Rust.", true, None).unwrap();
        store.save_skill("off", "Disabled", "Should not appear.", true, None).unwrap();
        store.toggle_skill("off").unwrap();
        let engine = GatewayEngine::new(store);

        let mut body = json!({ "messages": [{ "role": "user", "content": "Hi" }] });
        let has_cat = engine.inject_skills(&mut body, &["rust".into(), "off".into(), "missing".into(), "rust".into()]);
        assert!(!has_cat);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "system");
        assert!(msgs[0]["content"].as_str().unwrap().contains("Use idiomatic Rust."));
        assert!(!msgs[0]["content"].as_str().unwrap().contains("Should not appear."));
    }

    #[test]
    fn wildcard_skills_uses_progressive_disclosure_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let store = GatewayStore::new(dir.path()).unwrap();
        store.save_skill("rust", "Idiomatic Rust conventions", "VERY LONG RUST INSTRUCTIONS BODY", true, None).unwrap();
        let engine = GatewayEngine::new(store);

        let mut body = json!({ "messages": [{ "role": "user", "content": "Hi" }] });
        let has_cat = engine.inject_skills(&mut body, &["*".into()]);
        assert!(has_cat);
        let sys = body["messages"][0]["content"].as_str().unwrap();
        assert!(sys.contains("[Available Gateway Skills]"));
        assert!(sys.contains("rust: Idiomatic Rust conventions"));
        assert!(!sys.contains("VERY LONG RUST INSTRUCTIONS BODY"));
    }
}

mod guardrails_tests {
    use super::super::guardrails::{redact_secrets_in_body, trim_context_messages};
    use super::*;

    #[test]
    fn redacts_leaked_tokens_in_user_messages() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "Keep sk-proj-1234567890abcdef" },
                { "role": "user", "content": "My key is sk-proj-1234567890abcdef and ghp_1234567890abcdef" }
            ]
        });
        redact_secrets_in_body(&mut body);
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("1234567890abcdef"));
        let user_txt = body["messages"][1]["content"].as_str().unwrap();
        assert!(user_txt.contains("sk-proj-[REDACTED]"), "{user_txt}");
        assert!(user_txt.contains("ghp_[REDACTED]"), "{user_txt}");
    }

    #[test]
    fn redaction_leaves_ordinary_words_ending_in_sk_alone() {
        let code = "task-runner-config disk-usage-monitor Risk-assessment-v2 multitask-scheduler ask-user-question";
        let mut body = json!({ "messages": [{ "role": "tool", "content": code }] });
        redact_secrets_in_body(&mut body);
        assert_eq!(body["messages"][0]["content"], code);
    }

    #[test]
    fn redacts_keys_glued_to_escapes_and_other_text() {
        for before in ["\\n", "%3D", "\u{1b}[32m", "KEY=", "task-", "\\u003e"] {
            let mut body = json!({ "messages": [{ "role": "tool", "content": format!("{before}sk-1234567890abcdef") }] });
            redact_secrets_in_body(&mut body);
            assert_eq!(body["messages"][0]["content"], format!("{before}sk-[REDACTED]"));
        }
    }

    #[test]
    fn trims_old_messages_while_keeping_system_and_latest() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "sys" },
                { "role": "user", "content": "old message 1 that is quite long" },
                { "role": "assistant", "content": "old reply 1 that is also long" },
                { "role": "user", "content": "latest" }
            ]
        });
        trim_context_messages(&mut body, 35);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs.last().unwrap()["content"], "latest");
        assert!(msgs.len() < 4);
    }
}

mod activity_tests {
    use super::*;

    #[tokio::test]
    async fn is_busy_while_a_request_or_a_detached_run_is_going() {
        let hub = ActivityHub::default();
        assert!(!hub.is_busy());
        let work = hub.begin_work();
        assert!(hub.is_busy());
        drop(work);
        assert!(!hub.is_busy());

        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(stopped);
        hub.attach_task("run", run.abort_handle());
        assert!(hub.is_busy());
        stop.send(()).unwrap();
        run.await.unwrap().unwrap();
        assert!(!hub.is_busy(), "a finished run left in the list does not count");
    }

    #[test]
    fn tracks_subagent_lifecycle_and_rich_phases() {
        let hub = ActivityHub::default();
        let mut rx = hub.subscribe();
        let run = hub.create_run("sub_1".into(), Some("sess_1".into()), "Reviewer".into(), "auto".into());
        assert_eq!(run.phase, "queued");

        hub.emit_phase(
            "sub_1",
            Some("sess_1"),
            Some("Reviewer"),
            "calling_tool",
            "Calling tool `read_file`...",
            Some("oa/gpt-4o"),
            Some("read_file"),
        );
        let updated = hub.get_run("sub_1").unwrap();
        assert_eq!(updated.phase, "calling_tool");
        assert_eq!(updated.tool.as_deref(), Some("read_file"));

        hub.finish_run("sub_1", Some("LGTM".into()), None);
        assert_eq!(hub.get_run("sub_1").unwrap().phase, "completed");
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn builds_ide_style_metadata_for_file_operations() {
        let (meta_read, msg_read) = build_tool_activity_meta(
            "mcp__fs__read_file",
            &json!({ "path": "crates/eay-gateway-core/Cargo.toml", "start_line": 1, "end_line": 29 }),
        );
        assert_eq!(meta_read.action.as_deref(), Some("Analyzed"));
        assert_eq!(meta_read.file.as_deref(), Some("Cargo.toml"));
        assert_eq!(meta_read.lines.as_deref(), Some("L1-29"));
        assert_eq!(msg_read, "Analyzed Cargo.toml #L1-29");

        let (meta_edit, msg_edit) =
            build_tool_activity_meta("mcp__fs__edit_file", &json!({ "path": "src/models.rs", "old_string": "a", "new_string": "a\nb\nc" }));
        assert_eq!(meta_edit.action.as_deref(), Some("Edited"));
        assert_eq!(meta_edit.added, Some(3));
        assert_eq!(meta_edit.removed, Some(1));
        assert_eq!(msg_edit, "Edited models.rs +3 -1");
    }
}
