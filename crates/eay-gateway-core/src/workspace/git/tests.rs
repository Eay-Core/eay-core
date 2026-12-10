use super::*;

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create repo dir");
    assert!(run_git_sync(dir, &["init", "-b", "main"]).expect("git init").status.success());
    assert!(run_git_sync(dir, &["config", "user.email", "test@eay.dev"]).expect("email").status.success());
    assert!(run_git_sync(dir, &["config", "user.name", "Test"]).expect("name").status.success());
    std::fs::write(dir.join("README.md"), "hello\n").expect("write readme");
    assert!(run_git_sync(dir, &["add", "."]).expect("git add").status.success());
    assert!(run_git_sync(dir, &["commit", "-m", "init"]).expect("git commit").status.success());
}

#[test]
fn discovers_multi_repo_workspace_and_scopes_diffs_and_actions() {
    let tmp = std::env::temp_dir().join(format!("eay-multi-repo-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let repo_a = tmp.join("alpha");
    let repo_b = tmp.join("beta");
    init_repo(&repo_a);
    init_repo(&repo_b);

    // Modify a file in alpha and add an untracked file in beta
    std::fs::write(repo_a.join("README.md"), "hello\nworld\n").expect("modify alpha");
    std::fs::write(repo_b.join("notes.txt"), "draft\n").expect("add beta");

    let root_str = tmp.to_string_lossy().to_string();
    let status = git_changes(&root_str).expect("git_changes");
    assert_eq!(status["is_git"], true);
    assert_eq!(status["multi_repo"], true);
    let repos = status["repos"].as_array().expect("repos array");
    assert_eq!(repos.len(), 2);
    assert_eq!(repos[0]["path"], "alpha");
    assert_eq!(repos[0]["branch"], "main");
    assert_eq!(repos[0]["changes"].as_array().expect("alpha changes").len(), 1);
    assert_eq!(repos[0]["changes"][0]["path"], "alpha/README.md");
    assert_eq!(repos[0]["changes"][0]["repo_path"], "README.md");
    assert_eq!(repos[1]["path"], "beta");
    assert_eq!(repos[1]["changes"][0]["path"], "beta/notes.txt");

    // Diff resolves against the enclosing sub-repo automatically
    let diff = git_file_diff(&root_str, "alpha/README.md").expect("git_file_diff");
    assert_eq!(diff["path"], "alpha/README.md");
    assert_eq!(diff["original"], "hello\n");
    assert_eq!(diff["modified"], "hello\nworld\n");
    assert!(diff["diff"].as_str().unwrap_or("").contains("+world"));

    // Scoped git action commits only in alpha, leaving beta untouched
    let commit_res =
        git_action(&root_str, "commit", &[], Some("update alpha"), true, None, None, None, Some("alpha")).expect("commit alpha");
    assert_eq!(commit_res["ok"], true);

    let after = git_changes(&root_str).expect("git_changes after commit");
    let after_repos = after["repos"].as_array().expect("after repos");
    assert_eq!(after_repos[0]["changes"].as_array().expect("alpha clean").len(), 0);
    assert_eq!(after_repos[1]["changes"].as_array().expect("beta still dirty").len(), 1);

    let _ = std::fs::remove_dir_all(&tmp);
}
