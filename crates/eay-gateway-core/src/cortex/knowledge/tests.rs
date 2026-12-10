use super::*;
use std::fs;

fn input(title: &str, body: &str) -> KnowledgeInput {
    KnowledgeInput { kind: Some("convention".into()), title: title.into(), body: body.into(), sources: vec![], pinned: false }
}

#[test]
fn knowledge_crud_round_trips_through_markdown() {
    let dir = tempfile::tempdir().unwrap();
    let e = save_knowledge(dir.path(), None, &input("Use anyhow in bins", "Libraries use thiserror."), None).unwrap();
    assert_eq!(e.id, "use-anyhow-in-bins");
    let again = save_knowledge(dir.path(), None, &input("Use anyhow in bins", "x"), None).unwrap();
    assert_eq!(again.id, "use-anyhow-in-bins-2", "ids never collide");

    let got = get_knowledge(dir.path(), &e.id).unwrap().unwrap();
    assert_eq!(
        (got.title.as_str(), got.body.as_str(), got.kind.as_str()),
        ("Use anyhow in bins", "Libraries use thiserror.", "convention")
    );
    assert_eq!(list_knowledge(dir.path()).len(), 2);
    assert!(delete_knowledge(dir.path(), &e.id).unwrap());
    assert!(!delete_knowledge(dir.path(), &e.id).unwrap());
    assert!(get_knowledge(dir.path(), "../etc/passwd").is_err(), "path traversal rejected");
    assert!(save_knowledge(dir.path(), None, &KnowledgeInput { kind: Some("bogus".into()), ..input("t", "b") }, None).is_err());
}

#[test]
fn entries_go_stale_when_their_source_changes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("auth.rs"), "fn a() {}").unwrap();
    crate::cortex::refresh_map(dir.path()).unwrap();
    let e = save_knowledge(
        dir.path(),
        None,
        &KnowledgeInput { sources: vec!["auth.rs".into()], ..input("Auth flow", "Tokens refresh lazily.") },
        None,
    )
    .unwrap();
    assert!(!get_knowledge(dir.path(), &e.id).unwrap().unwrap().stale);

    fs::write(dir.path().join("auth.rs"), "fn a() { changed() }").unwrap();
    crate::cortex::refresh_map(dir.path()).unwrap();
    let stale = get_knowledge(dir.path(), &e.id).unwrap().unwrap();
    assert!(stale.stale);
    assert_eq!(serde_json::to_value(&stale).unwrap()["stale"], true, "the API sees it");
    let file = std::fs::read_to_string(dir.path().join(".eay/cortex/knowledge/auth-flow.md")).unwrap();
    assert!(!file.contains("stale"), "never written to disk: {file}");

    // Re-saving re-captures the hash and clears it.
    save_knowledge(dir.path(), Some(&e.id), &KnowledgeInput { sources: vec!["auth.rs".into()], ..input("Auth flow", "Updated.") }, None)
        .unwrap();
    assert!(!get_knowledge(dir.path(), &e.id).unwrap().unwrap().stale);
}

#[test]
fn proposals_need_approval_and_merge_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let p = propose(dir.path(), &input("Dev ports", "Gateway on 20129."), Some("s1")).unwrap();
    let merged = propose(dir.path(), &input("dev  PORTS", "Vite on 1420."), Some("s2")).unwrap();
    assert_eq!(p.id, merged.id, "same title merges into one pending proposal");
    assert!(merged.body.contains("20129") && merged.body.contains("1420"));
    assert!(list_knowledge(dir.path()).is_empty(), "nothing is knowledge before approval");

    let k = approve_proposal(dir.path(), &p.id, None).unwrap();
    assert_eq!(k.origin_session.as_deref(), Some("s1"));
    assert!(list_proposals(dir.path()).is_empty());

    // A later proposal for the same title is flagged and updates that entry on approval.
    let dup = propose(dir.path(), &input("Dev Ports", "Docs on 3000."), None).unwrap();
    assert_eq!(dup.duplicate_of.as_deref(), Some(k.id.as_str()));
    let updated = approve_proposal(dir.path(), &dup.id, None).unwrap();
    assert_eq!(updated.id, k.id);
    assert_eq!(list_knowledge(dir.path()).len(), 1);

    let r = propose(dir.path(), &input("Wrong idea", "nope"), None).unwrap();
    reject_proposal(dir.path(), &r.id).unwrap();
    assert!(list_proposals(dir.path()).is_empty());
    assert_eq!(list_knowledge(dir.path()).len(), 1);
}

#[test]
fn migration_imports_memory_md_and_metadata_once() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".eay")).unwrap();
    let md = "# Project Memory\n\nintro\n\n### Dev Server Ports (2026-11-29 10:00)\nGateway 20129.\n\n## [decision] [pinned] SQLite first\nNo extra services.\n";
    fs::write(dir.path().join(".eay/memory.md"), md).unwrap();
    let meta = serde_json::json!({ "cortex": { "memories": [
            { "id": "m1", "kind": "constraint", "title": "Never log tokens", "content": "Redact secrets.", "pinned": true },
            { "id": "m2", "kind": "fact", "title": "SQLite First", "content": "dup of memory.md" }
        ] } });
    assert_eq!(migrate_legacy_memory(dir.path(), &meta).unwrap(), 3);
    assert_eq!(migrate_legacy_memory(dir.path(), &meta).unwrap(), 0, "idempotent");

    let all = list_knowledge(dir.path());
    let find = |t: &str| all.iter().find(|k| k.title.eq_ignore_ascii_case(t)).unwrap();
    assert_eq!(find("Dev Server Ports").body, "Gateway 20129.");
    assert_eq!((find("Never log tokens").kind.as_str(), find("Never log tokens").pinned), ("pitfall", true));
    // metadata is imported first, so its "SQLite First" wins over the memory.md duplicate.
    assert_eq!(find("SQLite first").body, "dup of memory.md");
    assert!(dir.path().join(".eay/memory.md").is_file(), "memory.md is kept");
}

#[test]
fn verify_clears_stale_and_batch_proposals_work() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("lib.rs"), "pub fn v1() {}\n").unwrap();
    crate::cortex::refresh_map(dir.path()).unwrap();

    let saved = save_knowledge(
        dir.path(),
        None,
        &KnowledgeInput {
            kind: Some("fact".into()),
            title: "Lib entry".into(),
            body: "Main library.".into(),
            sources: vec!["lib.rs".into()],
            pinned: false,
        },
        None,
    )
    .unwrap();
    assert!(!saved.stale);

    fs::write(dir.path().join("lib.rs"), "pub fn v2() {}\n").unwrap();
    crate::cortex::refresh_map(dir.path()).unwrap();
    assert!(get_knowledge(dir.path(), &saved.id).unwrap().unwrap().stale);

    let verified = verify_knowledge(dir.path(), &saved.id).unwrap();
    assert!(!verified.stale);
    assert!(!get_knowledge(dir.path(), &saved.id).unwrap().unwrap().stale);

    propose(dir.path(), &input("Rule A", "Use A."), None).unwrap();
    propose(dir.path(), &input("Rule B", "Use B."), None).unwrap();
    let batch = approve_all_proposals(dir.path()).unwrap();
    assert_eq!(batch.len(), 2);
    assert!(list_proposals(dir.path()).is_empty());

    let (_, fallback) = build_bootstrap_digest(dir.path()).unwrap();
    let (filed, mode) = file_bootstrap_proposals(dir.path(), "not json", &fallback).unwrap();
    assert_eq!(mode, "heuristic");
    assert!(!filed.is_empty());
    assert_eq!(reject_all_proposals(dir.path()).unwrap(), filed.len());
}
