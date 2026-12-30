//! Isolated per-ticket Git worktrees (`.eay/worktrees/<KEY>`) enabling conflict-free parallel
//! agent runs, scoped diff inspection, 1-click merge into base branch, and 1-click GitHub PR push.

use super::resolve;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskWorktreeInfo {
    pub exists: bool,
    pub worktree_path: String,
    pub branch_name: String,
    pub base_branch: String,
    pub repo_dir: String,
}

fn run_git(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git").args(args).current_dir(dir).stdin(Stdio::null()).output().map_err(|e| format!("git failed: {e}"))
}

fn sanitize_slug(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .take(5)
        .collect::<Vec<_>>()
        .join("-")
}

fn resolve_repo_dir(project_root: &str, target_repo: Option<&str>) -> Result<PathBuf, String> {
    let root = super::canonical_root(Path::new(project_root)).map_err(|e| format!("Invalid project root: {e}"))?;
    let target = match target_repo.map(str::trim).filter(|s| !s.is_empty() && *s != ".") {
        Some(sub) => resolve(&root, sub)?,
        None => root,
    };
    if !target.join(".git").exists() {
        return Err("Target directory is not a Git repository".into());
    }
    Ok(target)
}

fn current_branch(repo_dir: &Path) -> String {
    run_git(repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|b| !b.is_empty() && b != "HEAD")
        .unwrap_or_else(|| "main".to_string())
}

fn ensure_git_exclude(repo_dir: &Path, pattern: &str) {
    let git_dir_out = run_git(repo_dir, &["rev-parse", "--git-common-dir"]);
    let Ok(out) = git_dir_out else { return };
    if !out.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let git_dir = if Path::new(&raw).is_absolute() { PathBuf::from(raw) } else { repo_dir.join(raw) };
    let info_dir = git_dir.join("info");
    let _ = fs::create_dir_all(&info_dir);
    let exclude_path = info_dir.join("exclude");
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    if !existing.lines().any(|l| l.trim() == pattern) {
        let mut next = existing;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(pattern);
        next.push('\n');
        let _ = fs::write(&exclude_path, next);
    }
}

fn worktree_dir_for(repo_dir: &Path, task_key: &str) -> PathBuf {
    let safe_key: String = task_key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    repo_dir.join(".eay").join("worktrees").join(safe_key)
}

/// Creates or reuses an isolated Git worktree at `<repo>/.eay/worktrees/<KEY>` on its own branch.
/// A branch that already exists is checked out as it is, so its commits are never lost.
pub fn ensure_task_worktree(
    project_root: &str,
    target_repo: Option<&str>,
    task_key: &str,
    task_title: &str,
    preferred_branch: Option<&str>,
) -> Result<TaskWorktreeInfo, String> {
    let repo_dir = resolve_repo_dir(project_root, target_repo)?;
    ensure_git_exclude(&repo_dir, ".eay/worktrees/");

    let base_branch = current_branch(&repo_dir);
    let branch_name = preferred_branch.map(str::trim).filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| {
        let slug = sanitize_slug(task_title);
        let key_lower = task_key.to_lowercase();
        if slug.is_empty() {
            format!("eay/{key_lower}")
        } else {
            format!("eay/{key_lower}-{slug}")
        }
    });

    let wt_dir = worktree_dir_for(&repo_dir, task_key);
    if wt_dir.join(".git").exists() {
        return Ok(TaskWorktreeInfo {
            exists: true,
            worktree_path: wt_dir.to_string_lossy().to_string(),
            branch_name,
            base_branch,
            repo_dir: repo_dir.to_string_lossy().to_string(),
        });
    }

    if let Some(parent) = wt_dir.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create worktrees dir: {e}"))?;
    }
    let _ = run_git(&repo_dir, &["worktree", "prune"]);

    let wt_str = wt_dir.to_string_lossy().to_string();
    let branch_ref = format!("refs/heads/{branch_name}");
    let git_ok = |args: &[&str]| run_git(&repo_dir, args).is_ok_and(|o| o.status.success());
    let branch_exists = git_ok(&["show-ref", "--verify", "--quiet", &branch_ref]);
    // A merged branch of ours starts over from HEAD instead of from the old base.
    let start_over = branch_name.starts_with("eay/") && git_ok(&["merge-base", "--is-ancestor", &branch_ref, "HEAD"]);
    let out = if branch_exists && !start_over {
        run_git(&repo_dir, &["worktree", "add", &wt_str, &branch_name])?
    } else {
        run_git(&repo_dir, &["worktree", "add", "-B", &branch_name, &wt_str, "HEAD"])?
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git worktree add failed: {stderr}"));
    }

    Ok(TaskWorktreeInfo { exists: true, worktree_path: wt_str, branch_name, base_branch, repo_dir: repo_dir.to_string_lossy().to_string() })
}

/// Inspects an existing task worktree: changed files (committed + uncommitted vs base) and unified diff.
pub fn inspect_task_worktree(
    project_root: &str,
    target_repo: Option<&str>,
    task_key: &str,
    branch_name: Option<&str>,
) -> Result<Value, String> {
    let repo_dir = resolve_repo_dir(project_root, target_repo)?;
    let base_branch = current_branch(&repo_dir);
    let wt_dir = worktree_dir_for(&repo_dir, task_key);
    let branch = branch_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("eay/{}", task_key.to_lowercase()));

    if !wt_dir.join(".git").exists() {
        return Ok(json!({
            "exists": false,
            "branch_name": branch,
            "base_branch": base_branch,
            "worktree_path": wt_dir.to_string_lossy(),
            "files": [],
            "diff": "",
        }));
    }

    // Collect porcelain status + diff against merge-base with base_branch
    let merge_base = run_git(&wt_dir, &["merge-base", "HEAD", &base_branch])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| base_branch.clone());

    let mut files: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Ok(committed) = run_git(&wt_dir, &["diff", "--name-status", &merge_base, "HEAD"]) {
        if committed.status.success() {
            for line in String::from_utf8_lossy(&committed.stdout).lines() {
                let mut parts = line.splitn(2, '\t');
                if let (Some(st), Some(p)) = (parts.next(), parts.next()) {
                    let clean = p.trim().to_string();
                    if seen.insert(clean.clone()) {
                        files.push(json!({ "path": clean, "status": st.trim() }));
                    }
                }
            }
        }
    }

    if let Ok(dirty) = run_git(&wt_dir, &["status", "--porcelain=v1", "-uall"]) {
        if dirty.status.success() {
            for line in String::from_utf8_lossy(&dirty.stdout).lines() {
                if line.len() < 4 {
                    continue;
                }
                let st = line[..2].trim().to_string();
                let p = line[3..].trim().to_string();
                if seen.insert(p.clone()) {
                    files.push(json!({ "path": p, "status": if st.is_empty() { "M".into() } else { st } }));
                }
            }
        }
    }

    let diff_out =
        run_git(&wt_dir, &["diff", &merge_base]).ok().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let clipped_diff: String = diff_out.chars().take(120_000).collect();

    Ok(json!({
        "exists": true,
        "branch_name": current_branch(&wt_dir),
        "base_branch": base_branch,
        "worktree_path": wt_dir.to_string_lossy(),
        "files": files,
        "diff": clipped_diff,
    }))
}

fn commit_worktree_if_dirty(wt_dir: &Path, message: &str) -> Result<bool, String> {
    let status = run_git(wt_dir, &["status", "--porcelain=v1"])?;
    if String::from_utf8_lossy(&status.stdout).trim().is_empty() {
        return Ok(false);
    }
    let add = run_git(wt_dir, &["add", "-A"])?;
    if !add.status.success() {
        return Err(format!("git add failed: {}", String::from_utf8_lossy(&add.stderr).trim()));
    }
    let commit = run_git(wt_dir, &["commit", "-m", message])?;
    if !commit.status.success() {
        let stderr = String::from_utf8_lossy(&commit.stderr).trim().to_string();
        if !stderr.contains("nothing to commit") {
            return Err(format!("git commit failed: {stderr}"));
        }
    }
    Ok(true)
}

/// Commits any pending worktree edits, merges the task branch into the base repository's active
/// branch, and removes `.eay/worktrees/<KEY>`.
pub fn merge_and_remove_task_worktree(
    project_root: &str,
    target_repo: Option<&str>,
    task_key: &str,
    task_title: &str,
    commit_message: Option<&str>,
) -> Result<Value, String> {
    let repo_dir = resolve_repo_dir(project_root, target_repo)?;
    let wt_dir = worktree_dir_for(&repo_dir, task_key);
    if !wt_dir.join(".git").exists() {
        return Ok(json!({ "merged": false, "reason": "no_worktree" }));
    }

    let wt_branch = current_branch(&wt_dir);
    let default_msg = format!("feat({}): {}", task_key.to_lowercase(), task_title);
    let msg = commit_message.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&default_msg);
    let committed = commit_worktree_if_dirty(&wt_dir, msg)?;

    // Merge wt_branch into repo_dir's current checked-out branch
    let base_branch = current_branch(&repo_dir);
    if wt_branch != base_branch {
        let merge_out = run_git(&repo_dir, &["merge", "--no-edit", &wt_branch])?;
        if !merge_out.status.success() {
            let _ = run_git(&repo_dir, &["merge", "--abort"]);
            let stderr = String::from_utf8_lossy(&merge_out.stderr).trim().to_string();
            return Err(format!("Merge conflict merging '{wt_branch}' into '{base_branch}': {stderr}"));
        }
    }

    let wt_str = wt_dir.to_string_lossy().to_string();
    let _ = run_git(&repo_dir, &["worktree", "remove", "--force", &wt_str]);
    let _ = fs::remove_dir_all(&wt_dir);
    let _ = run_git(&repo_dir, &["worktree", "prune"]);

    Ok(json!({
        "merged": true,
        "committed": committed,
        "branch": wt_branch,
        "into": base_branch,
    }))
}

/// Commits any pending worktree edits, pushes the task branch to `origin`, and returns
/// `(owner_repo_slug, head_branch, base_branch)` ready for GitHub Pull Request creation.
pub fn push_task_worktree(
    project_root: &str,
    target_repo: Option<&str>,
    task_key: &str,
    task_title: &str,
    commit_message: Option<&str>,
    github_token: Option<&str>,
) -> Result<(String, String, String), String> {
    let repo_dir = resolve_repo_dir(project_root, target_repo)?;
    let base_branch = current_branch(&repo_dir);
    let wt_dir = worktree_dir_for(&repo_dir, task_key);
    let work_dir = if wt_dir.join(".git").exists() { wt_dir.as_path() } else { repo_dir.as_path() };

    let head_branch = current_branch(work_dir);
    if head_branch == base_branch && work_dir == repo_dir.as_path() {
        return Err(format!("Task is on base branch '{base_branch}'; run the task in a branch/worktree before opening a PR."));
    }

    let default_msg = format!("feat({}): {}", task_key.to_lowercase(), task_title);
    let msg = commit_message.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&default_msg);
    let _ = commit_worktree_if_dirty(work_dir, msg)?;

    // Resolve origin owner/repo
    let remote_out = run_git(work_dir, &["remote", "get-url", "origin"])?;
    if !remote_out.status.success() {
        return Err("No `origin` remote configured in repository".into());
    }
    let remote_url = String::from_utf8_lossy(&remote_out.stdout).trim().to_string();
    let slug = parse_github_slug(&remote_url).ok_or_else(|| format!("Origin '{remote_url}' is not a GitHub repository"))?;

    // Push using transient http.extraheader if GitHub token is provided and remote is HTTPS
    let push_out = if let (Some(tok), true) = (github_token.filter(|t| !t.is_empty()), remote_url.starts_with("https://")) {
        use base64::Engine;
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{tok}"));
        let header = format!("AUTHORIZATION: basic {basic}");
        Command::new("git")
            .args(["-c", &format!("http.https://github.com/.extraheader={header}"), "push", "-u", "origin", &head_branch])
            .current_dir(work_dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git push failed: {e}"))?
    } else {
        run_git(work_dir, &["push", "-u", "origin", &head_branch])?
    };

    if !push_out.status.success() {
        let stderr = String::from_utf8_lossy(&push_out.stderr).trim().to_string();
        return Err(format!("git push failed: {stderr}"));
    }

    Ok((slug, head_branch, base_branch))
}

fn parse_github_slug(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches(".git").trim_end_matches('/');
    let after = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("git@github.com:"))
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))?;
    let parts: Vec<&str> = after.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        Some(format!("{}/{}", parts[0], parts[1]))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_create_inspect_and_merge_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(run_git(root, &["init", "-b", "main"]).unwrap().status.success());
        assert!(run_git(root, &["config", "user.email", "t@eay.dev"]).unwrap().status.success());
        assert!(run_git(root, &["config", "user.name", "Test"]).unwrap().status.success());
        // Windows runners default to autocrlf=true, which rewrites merged files with \r\n.
        assert!(run_git(root, &["config", "core.autocrlf", "false"]).unwrap().status.success());
        fs::write(root.join("app.txt"), "v1\n").unwrap();
        assert!(run_git(root, &["add", "."]).unwrap().status.success());
        assert!(run_git(root, &["commit", "-m", "init"]).unwrap().status.success());

        let root_str = root.to_string_lossy().to_string();
        let wt = ensure_task_worktree(&root_str, None, "EAY-7", "Add parallel worktree", None).unwrap();
        assert!(wt.exists);
        assert_eq!(wt.branch_name, "eay/eay-7-add-parallel-worktree");

        // Edit inside isolated worktree — main repo stays untouched!
        fs::write(Path::new(&wt.worktree_path).join("app.txt"), "v2\n").unwrap();
        fs::write(Path::new(&wt.worktree_path).join("feature.rs"), "pub fn ok() {}\n").unwrap();
        assert_eq!(fs::read_to_string(root.join("app.txt")).unwrap(), "v1\n");

        let inspected = inspect_task_worktree(&root_str, None, "EAY-7", Some(&wt.branch_name)).unwrap();
        assert_eq!(inspected["exists"], true);
        assert_eq!(inspected["files"].as_array().unwrap().len(), 2);

        let merged = merge_and_remove_task_worktree(&root_str, None, "EAY-7", "Add parallel worktree", None).unwrap();
        assert_eq!(merged["merged"], true);
        assert_eq!(fs::read_to_string(root.join("app.txt")).unwrap(), "v2\n");
        assert!(root.join("feature.rs").exists());
        assert!(!Path::new(&wt.worktree_path).exists());

        // Another run of the merged ticket starts from the current HEAD, not from the old base.
        fs::write(root.join("later.txt"), "later\n").unwrap();
        assert!(run_git(root, &["add", "."]).unwrap().status.success());
        assert!(run_git(root, &["commit", "-m", "later"]).unwrap().status.success());
        let again = ensure_task_worktree(&root_str, None, "EAY-7", "Add parallel worktree", Some(&wt.branch_name)).unwrap();
        assert!(Path::new(&again.worktree_path).join("later.txt").exists());
    }

    #[test]
    fn an_existing_branch_keeps_its_commits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| assert!(run_git(root, args).unwrap().status.success(), "git {args:?}");
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "t@eay.dev"]);
        git(&["config", "user.name", "Test"]);
        git(&["commit", "--allow-empty", "-m", "init"]);
        git(&["switch", "-c", "feat/mine"]);
        fs::write(root.join("mine.txt"), "work\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "my work"]);
        let root_str = root.to_string_lossy().to_string();

        // Git refuses a branch that is checked out in the project folder; the caller must hear about it.
        assert!(ensure_task_worktree(&root_str, None, "EAY-1", "Mine", Some("feat/mine")).is_err());

        git(&["switch", "main"]);
        let wt = ensure_task_worktree(&root_str, None, "EAY-1", "Mine", Some("feat/mine")).unwrap();
        assert!(Path::new(&wt.worktree_path).join("mine.txt").exists());
        git(&["cat-file", "-e", "feat/mine:mine.txt"]);
    }
}
