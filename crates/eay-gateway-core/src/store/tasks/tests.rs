use super::*;
use crate::store::GatewayStore;
use serde_json::json;

fn test_store_with_project() -> (GatewayStore, String) {
    let dir = std::env::temp_dir().join(format!("eay-tasks-test-{}", uuid::Uuid::new_v4().simple()));
    let store = GatewayStore::new(&dir).expect("open store");
    let project = store.save_project(None, "Eay Core", "", &json!({}), None).expect("create project");
    (store, project.id)
}

#[test]
fn crud_monotonic_keys_and_frontier_unblocking() {
    let (store, pid) = test_store_with_project();

    let t1 = store
        .create_task(
            &pid,
            &CreateTaskInput {
                title: "Schema & Store".into(),
                status: Some("ready".into()),
                priority: Some("high".into()),
                ..Default::default()
            },
        )
        .expect("create t1");
    assert_eq!(t1.key, "EAYC-1");
    assert!(!t1.is_blocked);

    let t2 = store
        .create_task(
            &pid,
            &CreateTaskInput {
                title: "HTTP API".into(),
                status: Some("ready".into()),
                blocked_by: vec![t1.id.clone()],
                ..Default::default()
            },
        )
        .expect("create t2");
    assert_eq!(t2.key, "EAYC-2");
    assert!(t2.is_blocked);
    assert_eq!(t2.blocked_by, vec![t1.id.clone()]);

    // Only t1 is in the unblocked frontier
    let frontier = store.list_frontier_tasks(&pid).expect("frontier");
    assert_eq!(frontier.len(), 1);
    assert_eq!(frontier[0].id, t1.id);

    // Completing t1 unblocks t2
    store.update_task(&pid, &t1.id, &UpdateTaskPatch { status: Some("done".into()), ..Default::default() }).expect("mark t1 done");
    let frontier_after = store.list_frontier_tasks(&pid).expect("frontier after");
    assert_eq!(frontier_after.len(), 1);
    assert_eq!(frontier_after[0].id, t2.id);
}

#[test]
fn rejects_direct_and_transitive_cycles() {
    let (store, pid) = test_store_with_project();
    let a = store.create_task(&pid, &CreateTaskInput { title: "A".into(), ..Default::default() }).expect("A");
    let b =
        store.create_task(&pid, &CreateTaskInput { title: "B".into(), blocked_by: vec![a.id.clone()], ..Default::default() }).expect("B");
    let c =
        store.create_task(&pid, &CreateTaskInput { title: "C".into(), blocked_by: vec![b.id.clone()], ..Default::default() }).expect("C");

    // Self-cycle rejected
    assert!(store.add_task_dependency(&pid, &a.id, &a.id).is_err());
    // Direct cycle B -> A when A -> B exists
    assert!(store.add_task_dependency(&pid, &a.id, &b.id).is_err());
    // Transitive 3-node cycle C -> A when A -> B -> C exists
    assert!(store.add_task_dependency(&pid, &a.id, &c.id).is_err());
}

#[test]
fn batch_create_resolves_temp_ids_and_rolls_back_on_cycle() {
    let (store, pid) = test_store_with_project();

    let created = store
        .create_tasks_batch(
            &pid,
            &[
                CreateTaskInput {
                    temp_id: Some("slice-1".into()),
                    title: "Slice 1".into(),
                    status: Some("ready".into()),
                    ..Default::default()
                },
                CreateTaskInput {
                    temp_id: Some("slice-2".into()),
                    title: "Slice 2".into(),
                    status: Some("ready".into()),
                    blocked_by_temp_ids: vec!["slice-1".into()],
                    ..Default::default()
                },
            ],
        )
        .expect("batch create");
    assert_eq!(created.len(), 2);
    assert!(!created[0].is_blocked);
    assert!(created[1].is_blocked);
    assert_eq!(created[1].blocked_by, vec![created[0].id.clone()]);

    // Cyclic batch must roll back atomically (leaving count at 2)
    let cyclic = store.create_tasks_batch(
        &pid,
        &[
            CreateTaskInput { temp_id: Some("x".into()), title: "X".into(), blocked_by_temp_ids: vec!["y".into()], ..Default::default() },
            CreateTaskInput { temp_id: Some("y".into()), title: "Y".into(), blocked_by_temp_ids: vec!["x".into()], ..Default::default() },
        ],
    );
    assert!(cyclic.is_err());
    assert_eq!(store.list_tasks(&pid).expect("list").len(), 2);
}

#[test]
fn task_tools_and_footprint_export_work() {
    let (store, pid) = test_store_with_project();
    let activity = crate::engine::ActivityHub::default();

    // Agent creates a task via built-in eay_tasks tool
    let created_json = call_task_tool(
        &store,
        &activity,
        &pid,
        "create_task",
        &serde_json::json!({
            "title": "Implement OAuth refresh",
            "description": "Handle token expiry cleanly",
            "status": "ready",
            "priority": "high",
            "labels": ["auth", "backend"],
            "acceptance_criteria": [
                { "id": "ac1", "text": "Retries on 401", "done": false },
                { "id": "ac2", "text": "Logs refresh metrics", "done": false }
            ]
        }),
        Some("test-agent"),
    );
    assert!(created_json.contains("Implement OAuth refresh"));

    let list_json =
        call_task_tool(&store, &activity, &pid, "list_tasks", &serde_json::json!({ "frontier_only": true }), Some("test-agent"));
    assert!(list_json.contains("EAYC-1"));

    let tasks = store.list_tasks(&pid).expect("list");
    let t1 = &tasks[0];

    // Start & finish a run
    let (running, run_row_id) = store.start_task_run(&pid, &t1.id, "run_test_1", "sess_test_1").expect("start run");
    assert_eq!(running.status, "in_progress");
    assert_eq!(running.active_run_id.as_deref(), Some("run_test_1"));
    assert_eq!(store.count_active_task_runs(&pid), 1);

    // Two requests of this run and one of another: only the first two count.
    for (run, input, output) in [("run_test_1", 1000, 100), ("run_test_1", 90, 10), ("run_other", 5000, 500)] {
        store.record_usage(&crate::store::UsageEntry {
            key_id: None,
            key_name: None,
            provider: Some("openai"),
            account_id: None,
            model: Some("gpt-4.1"),
            input_tokens: input,
            output_tokens: output,
            cached_tokens: 0,
            cache_write_tokens: (0, 0),
            duration_ms: 1,
            status: "success",
            status_code: 200,
            error: None,
            streaming: false,
            agent: None,
            team: None,
            project: None,
            source: None,
            app: None,
            cortex: None,
            run: Some(run),
            saved_chars: 0,
        });
    }
    store.finish_task_run(&pid, &t1.id, &run_row_id, "in_review", "All tests pass", "in_review").expect("finish run");
    let after = store.get_task_detail(&pid, &t1.id).expect("get").expect("some");
    assert_eq!(after.task.status, "in_review");
    assert!(after.task.active_run_id.is_none());
    assert_eq!(after.runs.len(), 1);
    assert_eq!(after.runs[0].outcome, "in_review");
    assert_eq!(after.runs[0].tokens, 1200);
    assert!((after.runs[0].cost_usd - crate::pricing::cost("gpt-4.1", 1090, 110, 0, (0, 0))).abs() < 1e-9);
    assert!(after.runs[0].cost_usd > 0.0);

    // Export deterministic Markdown footprint
    let tmp = tempfile::tempdir().expect("tempdir");
    let stale_dir = tmp.path().join(".eay").join("tasks");
    std::fs::create_dir_all(&stale_dir).expect("mkdir");
    std::fs::write(stale_dir.join("STALE-999-old.md"), "old").expect("write stale");

    let exported = store.export_tasks_to_footprint(&pid, tmp.path().to_str().expect("path")).expect("export");
    assert_eq!(exported["exported"], 1);
    assert_eq!(exported["removed"], 1);
    assert!(!stale_dir.join("STALE-999-old.md").exists());
    let exported_file = stale_dir.join("EAYC-1-implement-oauth-refresh.md");
    let md = std::fs::read_to_string(&exported_file).expect("read exported md");
    assert!(md.contains("key: EAYC-1"));
    assert!(md.contains("status: in_review"));
    assert!(md.contains("- [ ] Retries on 401"));
}
