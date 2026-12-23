use super::*;
use std::collections::HashMap;

#[test]
fn deduplicates_across_roots_and_marks_installed_and_updated() {
    let tmp = std::env::temp_dir().join(format!("eay-local-skills-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let dir_a = tmp.join("agents");
    let dir_b = tmp.join("claude");
    std::fs::create_dir_all(dir_a.join("rust-testing")).expect("dir_a rust-testing");
    std::fs::create_dir_all(dir_b.join("rust-testing")).expect("dir_b rust-testing");
    std::fs::create_dir_all(dir_b.join("new-skill")).expect("dir_b new-skill");

    std::fs::write(dir_a.join("rust-testing").join("SKILL.md"), "---\nname: rust-testing\ndescription: Rust tests\n---\nUse cargo test.")
        .expect("write a");
    // Duplicate name in second directory should merge source label instead of duplicating
    std::fs::write(dir_b.join("rust-testing").join("SKILL.md"), "---\nname: rust-testing\ndescription: Duplicate\n---\nUse cargo test.")
        .expect("write b dup");
    std::fs::write(dir_b.join("new-skill").join("SKILL.md"), "---\nname: new-skill\ndescription: Brand new\n---\nDo awesome things.")
        .expect("write b new");

    let mut existing = HashMap::new();
    existing.insert("rust-testing".to_string(), ("Use cargo test.".to_string(), "Rust tests".to_string()));

    let roots = vec![("agents".to_string(), dir_a), ("claude".to_string(), dir_b)];
    let mut lock_map = HashMap::new();
    lock_map.insert("rust-testing".to_string(), "owner/rust-skills".to_string());
    let (_, found) = scan_local_skill_roots(&roots, &existing, &lock_map);

    assert_eq!(found.len(), 2);
    assert_eq!(found[0].name, "new-skill");
    assert_eq!(found[0].status, "new");
    assert_eq!(found[1].name, "rust-testing");
    assert_eq!(found[1].status, "installed");
    assert_eq!(found[1].repo_source.as_deref(), Some("owner/rust-skills"));
    assert_eq!(found[1].sources, vec!["agents".to_string(), "claude".to_string()]);

    // Same instructions, but a description an older version read wrongly.
    existing.insert("rust-testing".to_string(), ("Use cargo test.".to_string(), ">".to_string()));
    let (_, found) = scan_local_skill_roots(&roots, &existing, &lock_map);
    assert_eq!(found.iter().find(|s| s.name == "rust-testing").map(|s| s.status), Some("updated"));

    let _ = std::fs::remove_dir_all(&tmp);
}
