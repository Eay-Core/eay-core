use super::parse_generated_task_drafts;

#[test]
fn parses_fenced_json_and_strips_self_cycles() {
    let raw = r#"```json
{
  "tasks": [
    { "temp_id": "t1", "title": "Schema", "priority": "high", "blocked_by_temp_ids": ["t1", "unknown"] },
    { "temp_id": "t2", "title": "UI", "priority": "medium", "blocked_by_temp_ids": ["t1"] }
  ]
}
```"#;
    let drafts = parse_generated_task_drafts(raw).expect("parse drafts");
    assert_eq!(drafts.len(), 2);
    assert!(drafts[0].blocked_by_temp_ids.is_empty());
    assert_eq!(drafts[1].blocked_by_temp_ids, vec!["t1"]);
}
