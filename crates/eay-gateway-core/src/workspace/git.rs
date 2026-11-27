//! Real Git inspection and safe structured Git actions confined to a project's root folder.

use super::{resolve, shown, MAX_CMD_OUTPUT_BYTES, MAX_READ_BYTES};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const SKIP_SCAN_DIRS: &[&str] =
    &["node_modules", "target", "dist", "build", "out", ".next", ".nuxt", ".svelte-kit", "vendor", ".venv", "venv", "__pycache__"];

fn run_git_sync(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("git failed: {e}"))
}

fn parse_numstat(stdout: &str, map: &mut std::collections::HashMap<String, (u64, u64)>) {
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(a), Some(r), Some(p)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let add = a.parse::<u64>().unwrap_or(0);
        let rem = r.parse::<u64>().unwrap_or(0);
        let entry = map.entry(p.trim().replace('\\', "/")).or_insert((0, 0));
        entry.0 += add;
        entry.1 += rem;
    }
}

fn is_git_root_dir(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// Discovers nested Git repositories up to 2 directory levels below `root`, skipping hidden
/// folders and common build/dependency directories. Does not recurse inside a found repo.
fn discover_sub_repos(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > 2 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') || SKIP_SCAN_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            if is_git_root_dir(&path) {
                if let Ok(canon) = path.canonicalize() {
                    out.push(canon);
                }
            } else if depth < 2 {
                walk(&path, depth + 1, out);
            }
        }
    }

    let mut repos = Vec::new();
    walk(root, 1, &mut repos);
    repos.sort();
    repos.dedup();
    repos
}

/// Finds the nearest enclosing Git repository for `target` within `root`.
fn find_enclosing_repo(root: &Path, target: &Path) -> PathBuf {
    let mut cur = if target.is_dir() { Some(target) } else { target.parent() };
    while let Some(dir) = cur {
        if !dir.starts_with(root) {
            break;
        }
        if is_git_root_dir(dir) {
            return dir.to_path_buf();
        }
        if dir == root {
            break;
        }
        cur = dir.parent();
    }
    root.to_path_buf()
}

struct SingleRepoSnapshot {
    repo_rel: String,
    name: String,
    branch: Option<String>,
    ahead: u64,
    behind: u64,
    changes: Vec<Value>,
}

fn inspect_single_repo(repo_dir: &Path, root: &Path) -> Result<SingleRepoSnapshot, String> {
    let status_out = run_git_sync(repo_dir, &["status", "--porcelain=v1", "-b", "-uall"])?;
    let status_text = String::from_utf8_lossy(&status_out.stdout);

    let mut branch: Option<String> = None;
    let mut ahead: u64 = 0;
    let mut behind: u64 = 0;
    let mut numstat = std::collections::HashMap::<String, (u64, u64)>::new();
    if let Ok(o) = run_git_sync(repo_dir, &["diff", "--numstat"]) {
        parse_numstat(&String::from_utf8_lossy(&o.stdout), &mut numstat);
    }
    if let Ok(o) = run_git_sync(repo_dir, &["diff", "--cached", "--numstat"]) {
        parse_numstat(&String::from_utf8_lossy(&o.stdout), &mut numstat);
    }

    let repo_rel = shown(root, repo_dir);
    let name = if repo_rel.is_empty() {
        repo_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| ".".to_string())
    } else {
        repo_rel.clone()
    };

    let mut changes = Vec::new();
    for line in status_text.lines() {
        if let Some(header) = line.strip_prefix("## ") {
            let main_part = header.split("...").next().unwrap_or(header);
            let b = main_part.split_whitespace().next().unwrap_or(main_part).trim();
            if !b.is_empty() && b != "HEAD" {
                branch = Some(b.to_string());
            } else if header.contains("No commits yet on ") {
                branch = header.split("No commits yet on ").nth(1).map(|s| s.trim().to_string());
            }
            if let Some(bracket) = header.split('[').nth(1).and_then(|s| s.split(']').next()) {
                for seg in bracket.split(',') {
                    let s = seg.trim();
                    if let Some(n) = s.strip_prefix("ahead ") {
                        ahead = n.trim().parse().unwrap_or(0);
                    } else if let Some(n) = s.strip_prefix("behind ") {
                        behind = n.trim().parse().unwrap_or(0);
                    }
                }
            }
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let raw_path = line[3..].trim().trim_matches('"');
        let repo_file_path = raw_path.rsplit(" -> ").next().unwrap_or(raw_path).replace('\\', "/");
        if repo_file_path.is_empty() {
            continue;
        }
        let full_path = if repo_rel.is_empty() { repo_file_path.clone() } else { format!("{repo_rel}/{repo_file_path}") };
        let staged = x != ' ' && x != '?';
        let status = match (x, y) {
            ('?', '?') => "U",
            ('A', _) => "A",
            ('D', _) | (_, 'D') => "D",
            ('R', _) => "R",
            _ => "M",
        };
        let (added, removed) = numstat.get(&repo_file_path).copied().unwrap_or((0, 0));
        changes.push(json!({
            "path": full_path,
            "repo_path": repo_file_path,
            "repo": repo_rel,
            "status": status,
            "staged": staged,
            "added": added,
            "removed": removed,
        }));
    }

    Ok(SingleRepoSnapshot { repo_rel, name, branch, ahead, behind, changes })
}

/// Returns real working-tree git status, branch info, and per-file `+added/-removed` counts.
/// Automatically discovers nested Git repositories when `root` is a multi-repo parent folder.
pub fn git_changes(root: &str) -> Result<Value, String> {
    let root = Path::new(root).canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;

    // 1. Root itself is a Git repository.
    if is_git_root_dir(&root) {
        let snap = inspect_single_repo(&root, &root)?;
        let repo_entry = json!({
            "path": snap.repo_rel,
            "name": snap.name,
            "branch": snap.branch,
            "ahead": snap.ahead,
            "behind": snap.behind,
            "changes": snap.changes,
        });
        return Ok(json!({
            "is_git": true,
            "multi_repo": false,
            "branch": snap.branch,
            "ahead": snap.ahead,
            "behind": snap.behind,
            "changes": snap.changes,
            "repos": [repo_entry],
        }));
    }

    // 2. Multi-repo workspace folder (e.g. `eay-corp/` containing `eay-core/`, `eay-workspace/`, ...).
    let sub_repos = discover_sub_repos(&root);
    if !sub_repos.is_empty() {
        let mut all_changes = Vec::new();
        let mut repo_entries = Vec::new();
        for repo_dir in sub_repos {
            if let Ok(snap) = inspect_single_repo(&repo_dir, &root) {
                all_changes.extend(snap.changes.iter().cloned());
                repo_entries.push(json!({
                    "path": snap.repo_rel,
                    "name": snap.name,
                    "branch": snap.branch,
                    "ahead": snap.ahead,
                    "behind": snap.behind,
                    "changes": snap.changes,
                }));
            }
        }
        return Ok(json!({
            "is_git": !repo_entries.is_empty(),
            "multi_repo": true,
            "branch": Value::Null,
            "ahead": 0,
            "behind": 0,
            "changes": all_changes,
            "repos": repo_entries,
        }));
    }

    // 3. Fallback: `root` might be a subdirectory inside an enclosing Git work tree.
    let check = run_git_sync(&root, &["rev-parse", "--is-inside-work-tree"]);
    let is_git = check.is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true");
    if !is_git {
        return Ok(json!({
            "is_git": false,
            "multi_repo": false,
            "branch": null,
            "ahead": 0,
            "behind": 0,
            "changes": [],
            "repos": [],
        }));
    }

    let snap = inspect_single_repo(&root, &root)?;
    let repo_entry = json!({
        "path": snap.repo_rel,
        "name": snap.name,
        "branch": snap.branch,
        "ahead": snap.ahead,
        "behind": snap.behind,
        "changes": snap.changes,
    });
    Ok(json!({
        "is_git": true,
        "multi_repo": false,
        "branch": snap.branch,
        "ahead": snap.ahead,
        "behind": snap.behind,
        "changes": snap.changes,
        "repos": [repo_entry],
    }))
}

/// Returns unified diff plus `HEAD` original vs current working-tree text for a single file.
/// Supports both single-repo and multi-repo workspaces by locating the nearest enclosing repo.
pub fn git_file_diff(root: &str, rel: &str) -> Result<Value, String> {
    let root = Path::new(root).canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let target = resolve(&root, rel)?;
    let rel_norm = shown(&root, &target);
    let repo_dir = find_enclosing_repo(&root, &target);
    let repo_rel = shown(&repo_dir, &target);

    let head_spec = format!("HEAD:{repo_rel}");
    let original = run_git_sync(&repo_dir, &["show", &head_spec])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let modified = if target.is_file() {
        let bytes = std::fs::read(&target).unwrap_or_default();
        String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_READ_BYTES)]).into_owned()
    } else {
        String::new()
    };

    let diff = run_git_sync(&repo_dir, &["diff", "HEAD", "--", &repo_rel])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    Ok(json!({
        "path": rel_norm,
        "diff": diff,
        "original": original,
        "modified": modified,
    }))
}

/// Runs a structured, safe Git action inside `root` (or a nested `repo` folder inside `root`):
/// stage, unstage, discard, commit, push, pull, branches, checkout, create_branch, log,
/// show_commit, stash, stash_pop, stash_list, diff_summary.
#[allow(clippy::too_many_arguments)]
pub fn git_action(
    root: &str,
    action: &str,
    paths: &[String],
    message: Option<&str>,
    stage_all: bool,
    branch: Option<&str>,
    commit: Option<&str>,
    limit: Option<u32>,
    repo: Option<&str>,
) -> Result<Value, String> {
    let root = Path::new(root).canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let work_dir = if let Some(r) = repo.map(str::trim).filter(|r| !r.is_empty() && *r != ".") {
        let resolved = resolve(&root, r)?;
        if !resolved.is_dir() {
            return Err(format!("Repository folder '{r}' not found"));
        }
        resolved
    } else if !is_git_root_dir(&root) && !paths.is_empty() {
        let first = resolve(&root, &paths[0])?;
        find_enclosing_repo(&root, &first)
    } else {
        root.clone()
    };

    let mut clean_paths: Vec<String> = Vec::new();
    for p in paths {
        let resolved = match resolve(&root, p) {
            Ok(candidate) if candidate.starts_with(&work_dir) => candidate,
            _ => resolve(&work_dir, p)?,
        };
        let rel = shown(&work_dir, &resolved);
        if !rel.is_empty() {
            clean_paths.push(rel);
        }
    }

    let exec = |args: &[String]| -> Result<String, String> {
        let str_args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_git_sync(&work_dir, &str_args)?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !out.status.success() {
            return Err(if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("git {} failed", args.join(" "))
            });
        }
        Ok(if !stdout.is_empty() { stdout } else { stderr })
    };

    let validate_ref = |raw: Option<&str>, label: &str| -> Result<String, String> {
        let val = raw.map(str::trim).unwrap_or("");
        if val.is_empty() {
            return Err(format!("{label} is required"));
        }
        if val.starts_with('-') || val.contains("..") || val.contains(char::is_whitespace) {
            return Err(format!("Invalid {label}: '{val}'"));
        }
        Ok(val.to_string())
    };

    match action {
        "branches" => {
            let out = exec(&[
                "for-each-ref".into(),
                "--sort=-committerdate".into(),
                "--format=%(HEAD)\t%(refname:short)\t%(upstream:short)".into(),
                "refs/heads".into(),
            ])?;
            let mut branches = Vec::new();
            let mut current: Option<String> = None;
            for line in out.lines() {
                let mut parts = line.split('\t');
                let head = parts.next().unwrap_or("").trim();
                let name = parts.next().unwrap_or("").trim();
                let upstream = parts.next().unwrap_or("").trim();
                if name.is_empty() {
                    continue;
                }
                let is_cur = head == "*";
                if is_cur {
                    current = Some(name.to_string());
                }
                branches.push(json!({
                    "name": name,
                    "current": is_cur,
                    "upstream": if upstream.is_empty() { Value::Null } else { Value::String(upstream.to_string()) },
                }));
            }
            return Ok(json!({ "ok": true, "action": action, "current": current, "branches": branches, "output": "" }));
        }
        "checkout" => {
            let b = validate_ref(branch, "Branch name")?;
            let output = exec(&["checkout".into(), b])?;
            return Ok(json!({ "ok": true, "action": action, "output": output }));
        }
        "create_branch" => {
            let b = validate_ref(branch, "Branch name")?;
            let output = exec(&["checkout".into(), "-b".into(), b])?;
            return Ok(json!({ "ok": true, "action": action, "output": output }));
        }
        "log" => {
            let n = limit.unwrap_or(20).clamp(1, 100);
            let out = run_git_sync(&work_dir, &["log", "-n", &n.to_string(), "--pretty=format:%H\x1f%h\x1f%s\x1f%an\x1f%cr"])?;
            let mut commits = Vec::new();
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let parts: Vec<&str> = line.split('\x1f').collect();
                    if parts.len() >= 5 {
                        commits.push(json!({
                            "hash": parts[0],
                            "short_hash": parts[1],
                            "subject": parts[2],
                            "author": parts[3],
                            "date_relative": parts[4],
                        }));
                    }
                }
            }
            return Ok(json!({ "ok": true, "action": action, "commits": commits, "output": "" }));
        }
        "show_commit" => {
            let h = validate_ref(commit, "Commit hash")?;
            let mut output = exec(&["show".into(), "--stat".into(), "--patch".into(), h])?;
            if output.len() > MAX_CMD_OUTPUT_BYTES {
                let cut = output.floor_char_boundary(MAX_CMD_OUTPUT_BYTES);
                output.truncate(cut);
                output.push_str("\n… commit diff truncated at 64 KB\n");
            }
            return Ok(json!({ "ok": true, "action": action, "output": output }));
        }
        "stash" => {
            let msg = message.map(str::trim).filter(|m| !m.is_empty()).unwrap_or("eay-workspace stash");
            let output = exec(&["stash".into(), "push".into(), "-u".into(), "-m".into(), msg.into()])?;
            return Ok(json!({ "ok": true, "action": action, "output": output }));
        }
        "stash_pop" => {
            let output = exec(&["stash".into(), "pop".into()])?;
            return Ok(json!({ "ok": true, "action": action, "output": output }));
        }
        "stash_list" => {
            let out = run_git_sync(&work_dir, &["stash", "list", "--pretty=format:%gd\x1f%gs"])?;
            let mut stashes = Vec::new();
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let mut parts = line.splitn(2, '\x1f');
                    if let (Some(r), Some(m)) = (parts.next(), parts.next()) {
                        stashes.push(json!({ "ref": r, "message": m }));
                    }
                }
            }
            return Ok(json!({ "ok": true, "action": action, "stashes": stashes, "output": "" }));
        }
        "diff_summary" => {
            let status = run_git_sync(&work_dir, &["status", "--short"])
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let staged_diff = run_git_sync(&work_dir, &["diff", "--cached"])
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let raw_diff = if !staged_diff.trim().is_empty() {
                staged_diff
            } else {
                run_git_sync(&work_dir, &["diff"]).ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
            };
            let mut combined = format!("Status:\n{status}\nDiff:\n{raw_diff}");
            if combined.len() > 12_000 {
                let cut = combined.floor_char_boundary(12_000);
                combined.truncate(cut);
                combined.push_str("\n… truncated");
            }
            return Ok(json!({ "ok": true, "action": action, "output": combined }));
        }
        _ => {}
    }

    let output = match action {
        "stage" => {
            if clean_paths.is_empty() {
                exec(&["add".into(), "-A".into()])?
            } else {
                let mut args = vec!["add".into(), "--".into()];
                args.extend(clean_paths);
                exec(&args)?
            }
        }
        "unstage" => {
            if clean_paths.is_empty() {
                exec(&["reset".into(), "HEAD".into()])?
            } else {
                let mut args = vec!["reset".into(), "HEAD".into(), "--".into()];
                args.extend(clean_paths);
                exec(&args)?
            }
        }
        "discard" => {
            if clean_paths.is_empty() {
                return Err("Specify at least one path to discard".into());
            }
            for rel in &clean_paths {
                let tracked = run_git_sync(&work_dir, &["ls-files", "--error-unmatch", "--", rel]).is_ok_and(|o| o.status.success());
                if tracked {
                    let _ = exec(&["reset".into(), "HEAD".into(), "--".into(), rel.clone()]);
                    exec(&["checkout".into(), "--".into(), rel.clone()])?;
                } else {
                    let target = resolve(&work_dir, rel)?;
                    if target != work_dir && target.is_file() {
                        std::fs::remove_file(&target).map_err(|e| e.to_string())?;
                    }
                }
            }
            format!("Discarded {} file(s)", clean_paths.len())
        }
        "commit" => {
            let msg = message.map(str::trim).unwrap_or("");
            if msg.is_empty() {
                return Err("Commit message is required".into());
            }
            if stage_all {
                exec(&["add".into(), "-A".into()])?;
            }
            exec(&["commit".into(), "-m".into(), msg.into()])?
        }
        "push" => exec(&["push".into()])?,
        "pull" => exec(&["pull".into(), "--ff-only".into()])?,
        other => return Err(format!("Unknown git action '{other}'")),
    };

    Ok(json!({ "ok": true, "action": action, "output": output }))
}

/// Async git status helper used by the `eay_project/git_status` LLM tool.
pub(crate) async fn run_git_status(root: &Path, args: &Value) -> Result<String, String> {
    let root = root.canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let include_diff = args["include_diff"].as_bool().unwrap_or(false);

    let run_git = |git_args: &[&str]| {
        let dir = root.clone();
        let owned: Vec<String> = git_args.iter().map(|s| s.to_string()).collect();
        async move {
            let out = tokio::process::Command::new("git")
                .args(&owned)
                .current_dir(&dir)
                .stdin(std::process::Stdio::null())
                .output()
                .await
                .map_err(|e| format!("git failed: {e}"))?;
            let text = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
            let err = String::from_utf8_lossy(&out.stderr).trim_end().to_string();
            if !out.status.success() {
                return Err(if err.is_empty() { text } else { err });
            }
            Ok(text)
        }
    };

    let status = run_git(&["status", "--short", "--branch"]).await?;
    let log = run_git(&["log", "-n", "5", "--oneline"]).await.unwrap_or_default();
    let mut out = format!("=== git status ===\n{status}\n");
    if !log.is_empty() {
        out.push_str(&format!("\n=== recent commits ===\n{log}\n"));
    }
    if include_diff {
        if let Ok(diff) = run_git(&["diff", "--stat"]).await {
            if !diff.is_empty() {
                out.push_str(&format!("\n=== diff stat ===\n{diff}\n"));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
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
}
