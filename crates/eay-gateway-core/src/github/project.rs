use super::*;
use crate::store::GatewayStore;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

/// Parses `owner/repo` from HTTPS, SSH, or credentialed GitHub remote URLs.
pub fn parse_github_remote(remote_url: &str) -> Option<(String, String)> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    let path = if let Some(rest) =
        lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")).or_else(|| lower.strip_prefix("git://"))
    {
        let offset = trimmed.len() - rest.len();
        let orig_rest = &trimmed[offset..];
        // Strip optional `user@` or `user:token@` before host
        let host_and_path = orig_rest.split_once('@').map(|(_, after)| after).unwrap_or(orig_rest);
        let (host, p) = host_and_path.split_once('/')?;
        let host_lc = host.to_ascii_lowercase();
        if host_lc != "github.com" && host_lc != "www.github.com" {
            return None;
        }
        p
    } else if let Some(rest) = lower.strip_prefix("ssh://") {
        let offset = trimmed.len() - rest.len();
        let orig_rest = &trimmed[offset..];
        let host_and_path = orig_rest.split_once('@').map(|(_, after)| after).unwrap_or(orig_rest);
        let (host_port, p) = host_and_path.split_once('/')?;
        let host = host_port.split(':').next().unwrap_or("").to_ascii_lowercase();
        if host != "github.com" && host != "www.github.com" {
            return None;
        }
        p
    } else {
        let idx = lower.find("github.com:")?;
        &trimmed[idx + "github.com:".len()..]
    };
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

/// Pure-Rust `.git/config` reader (handles standard `.git/` dirs and worktree/submodule `.git` files)
/// so GitHub detection still succeeds even when `git` is missing from a desktop GUI `PATH` or when
/// the remote is not named `origin`.
pub(super) fn detect_github_from_git_config(root: &Path) -> Option<(String, String)> {
    let dot_git = root.join(".git");
    let config_path = if dot_git.is_dir() {
        dot_git.join("config")
    } else if dot_git.is_file() {
        let raw = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir = raw.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?.trim();
        let resolved = Path::new(gitdir);
        let dir = if resolved.is_absolute() { resolved.to_path_buf() } else { root.join(resolved) };
        // Worktrees point to `.git/worktrees/<name>`; the shared config lives in `commondir` (two levels up).
        let direct = dir.join("config");
        if direct.is_file() {
            direct
        } else {
            let common = std::fs::read_to_string(dir.join("commondir")).ok().map(|c| dir.join(c.trim()).join("config"));
            common.filter(|p| p.is_file())?
        }
    } else {
        return None;
    };

    let content = std::fs::read_to_string(config_path).ok()?;
    let mut current_remote: Option<String> = None;
    let mut fallback: Option<(String, String)> = None;
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            current_remote = t.strip_prefix("[remote \"").and_then(|r| r.strip_suffix("\"]")).map(|s| s.to_string());
            continue;
        }
        if let Some(ref rem) = current_remote {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case("url") {
                    if let Some(parsed) = parse_github_remote(v.trim()) {
                        if rem == "origin" {
                            return Some(parsed);
                        }
                        if fallback.is_none() {
                            fallback = Some(parsed);
                        }
                    }
                }
            }
        }
    }
    fallback
}

pub(super) fn detect_project_github_repo(root: &str) -> Option<(String, String)> {
    let root_path = Path::new(root);
    // Prefer fast pure-Rust `.git/config` read (works regardless of GUI PATH, worktrees, or remote name).
    if let Some(found) = detect_github_from_git_config(root_path) {
        return Some(found);
    }
    // Fallback to `git remote get-url origin` (handles repos whose `.git` lives in a parent directory).
    let output = Command::new("git").arg("-C").arg(root_path).args(["remote", "get-url", "origin"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&output.stdout);
    parse_github_remote(&url)
}

pub(super) async fn gh_get_json(client: &reqwest::Client, token: Option<&str>, url: &str) -> Result<Value, String> {
    let mut req = client.get(url).header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.map_err(|e| format!("GitHub request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API HTTP {}", resp.status().as_u16()));
    }
    resp.json().await.map_err(|e| format!("Invalid GitHub JSON: {e}"))
}

/// Discover GitHub repos either at `root` itself (single-repo) or across immediate child folders
/// (multi-repo workspace like `eay-corp/` containing `eay-core/` and `eay-workspace/`).
pub fn detect_project_github_repos(root: &str) -> Vec<(String, String, String)> {
    if let Some((owner, repo)) = detect_project_github_repo(root) {
        return vec![(".".to_string(), owner, repo)];
    }
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || matches!(name, "node_modules" | "target" | "dist" | "build") {
            continue;
        }
        if !path.join(".git").exists() {
            continue;
        }
        if let Some(path_str) = path.to_str() {
            if let Some((owner, repo)) = detect_project_github_repo(path_str) {
                found.push((name.to_string(), owner, repo));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

pub(super) fn resolve_project_repo(discovered: &[(String, String, String)], repo_override: Option<&str>) -> Option<(String, String)> {
    if let Some(wanted) = repo_override.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((_, o, r)) = discovered.iter().find(|(_, o, r)| format!("{o}/{r}").eq_ignore_ascii_case(wanted)) {
            return Some((o.clone(), r.clone()));
        }
    }
    discovered.first().map(|(_, o, r)| (o.clone(), r.clone()))
}

pub(super) fn map_labels_detailed(item: &Value) -> Vec<Value> {
    item.get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|l| {
                    let name = l.get("name").and_then(Value::as_str)?;
                    Some(json!({
                        "name": name,
                        "color": l.get("color").and_then(Value::as_str).unwrap_or(""),
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn map_comments(raw: Option<Value>) -> Vec<Value> {
    raw.and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|c| {
            json!({
                "id": c.get("id").and_then(Value::as_u64).unwrap_or(0),
                "user": c.pointer("/user/login").and_then(Value::as_str).unwrap_or(""),
                "user_avatar": c.pointer("/user/avatar_url").and_then(Value::as_str).unwrap_or(""),
                "body": c.get("body").and_then(Value::as_str).unwrap_or(""),
                "created_at": c.get("created_at").and_then(Value::as_str).unwrap_or(""),
                "updated_at": c.get("updated_at").and_then(Value::as_str).unwrap_or(""),
                "html_url": c.get("html_url").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect()
}

pub async fn project_github_summary(store: &GatewayStore, root: &str) -> Result<Value, String> {
    project_github_summary_with_options(store, root, None, "all", "all").await
}

pub async fn project_github_summary_with_options(
    store: &GatewayStore,
    root: &str,
    repo_override: Option<&str>,
    pr_state: &str,
    issue_state: &str,
) -> Result<Value, String> {
    let root_owned = root.to_string();
    let discovered = tokio::task::spawn_blocking(move || detect_project_github_repos(&root_owned))
        .await
        .map_err(|e| format!("Failed to inspect git remote: {e}"))?;

    let repos_json: Vec<Value> = discovered
        .iter()
        .map(|(subpath, owner, repo)| {
            json!({
                "path": subpath,
                "owner": owner,
                "name": repo,
                "full_name": format!("{owner}/{repo}"),
                "html_url": format!("https://github.com/{owner}/{repo}"),
            })
        })
        .collect();

    let Some((owner, repo)) = resolve_project_repo(&discovered, repo_override) else {
        return Ok(json!({
            "connected": load_auth(store).is_some(),
            "detected": false,
            "repo": null,
            "repos": [],
            "pull_requests": [],
            "issues": [],
            "workflow_runs": [],
            "branches": [],
        }));
    };

    let pr_state = match pr_state {
        "open" | "closed" | "all" => pr_state,
        _ => "all",
    };
    let issue_state = match issue_state {
        "open" | "closed" | "all" => issue_state,
        _ => "all",
    };

    let auth = load_auth(store);
    let token_ref = auth.as_ref().map(|a| a.token.as_str());
    let client = http_client()?;

    let repo_url = format!("https://api.github.com/repos/{owner}/{repo}");
    let prs_url = format!("https://api.github.com/repos/{owner}/{repo}/pulls?state={pr_state}&sort=updated&direction=desc&per_page=30");
    let issues_url =
        format!("https://api.github.com/repos/{owner}/{repo}/issues?state={issue_state}&sort=updated&direction=desc&per_page=30");
    let runs_url = format!("https://api.github.com/repos/{owner}/{repo}/actions/runs?per_page=15");
    let branches_url = format!("https://api.github.com/repos/{owner}/{repo}/branches?per_page=50");

    let (repo_res, prs_res, issues_res, runs_res, branches_res) = tokio::join!(
        gh_get_json(&client, token_ref, &repo_url),
        gh_get_json(&client, token_ref, &prs_url),
        gh_get_json(&client, token_ref, &issues_url),
        gh_get_json(&client, token_ref, &runs_url),
        gh_get_json(&client, token_ref, &branches_url),
    );

    let repo_meta = repo_res.ok();
    let default_branch = repo_meta.as_ref().and_then(|v| v.get("default_branch").and_then(Value::as_str)).unwrap_or("main").to_string();

    let pull_requests: Vec<Value> = prs_res
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|pr| {
            let labels: Vec<String> = pr
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(|l| l.get("name").and_then(Value::as_str).map(str::to_string)).collect())
                .unwrap_or_default();
            json!({
                "number": pr.get("number").and_then(Value::as_u64).unwrap_or(0),
                "title": pr.get("title").and_then(Value::as_str).unwrap_or(""),
                "state": pr.get("state").and_then(Value::as_str).unwrap_or("open"),
                "draft": pr.get("draft").and_then(Value::as_bool).unwrap_or(false),
                "merged_at": pr.get("merged_at").and_then(Value::as_str),
                "html_url": pr.get("html_url").and_then(Value::as_str).unwrap_or(""),
                "user": pr.pointer("/user/login").and_then(Value::as_str).unwrap_or(""),
                "user_avatar": pr.pointer("/user/avatar_url").and_then(Value::as_str).unwrap_or(""),
                "head_ref": pr.pointer("/head/ref").and_then(Value::as_str).unwrap_or(""),
                "base_ref": pr.pointer("/base/ref").and_then(Value::as_str).unwrap_or(""),
                "labels": labels,
                "label_details": map_labels_detailed(&pr),
                "body": pr.get("body").and_then(Value::as_str).unwrap_or(""),
                "created_at": pr.get("created_at").and_then(Value::as_str).unwrap_or(""),
                "updated_at": pr.get("updated_at").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect();

    // GitHub's /issues endpoint includes PRs; filter them out cleanly.
    let issues: Vec<Value> = issues_res
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|item| item.get("pull_request").is_none())
        .map(|issue| {
            let labels: Vec<String> = issue
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(|l| l.get("name").and_then(Value::as_str).map(str::to_string)).collect())
                .unwrap_or_default();
            let assignees: Vec<String> = issue
                .get("assignees")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(|a| a.get("login").and_then(Value::as_str).map(str::to_string)).collect())
                .unwrap_or_default();
            json!({
                "number": issue.get("number").and_then(Value::as_u64).unwrap_or(0),
                "title": issue.get("title").and_then(Value::as_str).unwrap_or(""),
                "state": issue.get("state").and_then(Value::as_str).unwrap_or("open"),
                "state_reason": issue.get("state_reason").and_then(Value::as_str),
                "html_url": issue.get("html_url").and_then(Value::as_str).unwrap_or(""),
                "user": issue.pointer("/user/login").and_then(Value::as_str).unwrap_or(""),
                "user_avatar": issue.pointer("/user/avatar_url").and_then(Value::as_str).unwrap_or(""),
                "labels": labels,
                "label_details": map_labels_detailed(&issue),
                "assignees": assignees,
                "body": issue.get("body").and_then(Value::as_str).unwrap_or(""),
                "comments": issue.get("comments").and_then(Value::as_u64).unwrap_or(0),
                "created_at": issue.get("created_at").and_then(Value::as_str).unwrap_or(""),
                "updated_at": issue.get("updated_at").and_then(Value::as_str).unwrap_or(""),
                "closed_at": issue.get("closed_at").and_then(Value::as_str),
            })
        })
        .collect();

    let workflow_runs: Vec<Value> = runs_res
        .ok()
        .and_then(|v| v.get("workflow_runs").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|run| {
            json!({
                "id": run.get("id").and_then(Value::as_u64).unwrap_or(0),
                "run_number": run.get("run_number").and_then(Value::as_u64).unwrap_or(0),
                "name": run.get("name").and_then(Value::as_str).unwrap_or(""),
                "display_title": run.get("display_title").and_then(Value::as_str).unwrap_or(""),
                "status": run.get("status").and_then(Value::as_str).unwrap_or(""),
                "conclusion": run.get("conclusion").and_then(Value::as_str),
                "head_branch": run.get("head_branch").and_then(Value::as_str).unwrap_or(""),
                "head_sha": run.get("head_sha").and_then(Value::as_str).unwrap_or(""),
                "actor": run.pointer("/actor/login").and_then(Value::as_str).unwrap_or(""),
                "event": run.get("event").and_then(Value::as_str).unwrap_or(""),
                "html_url": run.get("html_url").and_then(Value::as_str).unwrap_or(""),
                "created_at": run.get("created_at").and_then(Value::as_str).unwrap_or(""),
                "updated_at": run.get("updated_at").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect();

    let mut branches: Vec<Value> = branches_res
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|b| {
            let name = b.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let is_default = name == default_branch;
            json!({
                "name": name,
                "protected": b.get("protected").and_then(Value::as_bool).unwrap_or(false),
                "commit_sha": b.pointer("/commit/sha").and_then(Value::as_str).unwrap_or(""),
                "is_default": is_default,
                "html_url": format!("https://github.com/{owner}/{repo}/tree/{name}"),
            })
        })
        .collect();
    // Put default branch first, then protected branches, then alphabetical.
    branches.sort_by(|a, b| {
        let ad = a["is_default"].as_bool().unwrap_or(false);
        let bd = b["is_default"].as_bool().unwrap_or(false);
        let ap = a["protected"].as_bool().unwrap_or(false);
        let bp = b["protected"].as_bool().unwrap_or(false);
        bd.cmp(&ad).then_with(|| bp.cmp(&ap)).then_with(|| a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or("")))
    });

    Ok(json!({
        "connected": auth.is_some(),
        "detected": true,
        "repo": {
            "owner": owner,
            "name": repo,
            "full_name": format!("{owner}/{repo}"),
            "html_url": format!("https://github.com/{owner}/{repo}"),
            "default_branch": default_branch,
            "description": repo_meta.as_ref().and_then(|v| v.get("description").and_then(Value::as_str)),
            "private": repo_meta.as_ref().and_then(|v| v.get("private").and_then(Value::as_bool)).unwrap_or(false),
            "stargazers_count": repo_meta.as_ref().and_then(|v| v.get("stargazers_count").and_then(Value::as_u64)).unwrap_or(0),
            "forks_count": repo_meta.as_ref().and_then(|v| v.get("forks_count").and_then(Value::as_u64)).unwrap_or(0),
        },
        "repos": repos_json,
        "pull_requests": pull_requests,
        "issues": issues,
        "workflow_runs": workflow_runs,
        "branches": branches,
    }))
}

pub async fn project_github_pr_detail(store: &GatewayStore, root: &str, repo_override: Option<&str>, number: u64) -> Result<Value, String> {
    let root_owned = root.to_string();
    let discovered = tokio::task::spawn_blocking(move || detect_project_github_repos(&root_owned))
        .await
        .map_err(|e| format!("Failed to inspect git remote: {e}"))?;
    let Some((owner, repo)) = resolve_project_repo(&discovered, repo_override) else {
        return Err("No GitHub repository detected for this project.".to_string());
    };
    let auth = load_auth(store);
    let token_ref = auth.as_ref().map(|a| a.token.as_str());
    let client = http_client()?;

    let pr_url = format!("https://api.github.com/repos/{owner}/{repo}/pulls/{number}");
    let comments_url = format!("https://api.github.com/repos/{owner}/{repo}/issues/{number}/comments?per_page=30");
    let files_url = format!("https://api.github.com/repos/{owner}/{repo}/pulls/{number}/files?per_page=50");

    let (pr_res, comments_res, files_res) = tokio::join!(
        gh_get_json(&client, token_ref, &pr_url),
        gh_get_json(&client, token_ref, &comments_url),
        gh_get_json(&client, token_ref, &files_url),
    );

    let pr = pr_res?;
    let files: Vec<Value> = files_res
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|f| {
            json!({
                "filename": f.get("filename").and_then(Value::as_str).unwrap_or(""),
                "status": f.get("status").and_then(Value::as_str).unwrap_or("modified"),
                "additions": f.get("additions").and_then(Value::as_u64).unwrap_or(0),
                "deletions": f.get("deletions").and_then(Value::as_u64).unwrap_or(0),
                "changes": f.get("changes").and_then(Value::as_u64).unwrap_or(0),
                "patch": f.get("patch").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect();
    let reviewers: Vec<String> = pr
        .get("requested_reviewers")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|r| r.get("login").and_then(Value::as_str).map(str::to_string)).collect())
        .unwrap_or_default();

    Ok(json!({
        "number": pr.get("number").and_then(Value::as_u64).unwrap_or(number),
        "title": pr.get("title").and_then(Value::as_str).unwrap_or(""),
        "state": pr.get("state").and_then(Value::as_str).unwrap_or("open"),
        "draft": pr.get("draft").and_then(Value::as_bool).unwrap_or(false),
        "merged": pr.get("merged").and_then(Value::as_bool).unwrap_or(false),
        "merged_at": pr.get("merged_at").and_then(Value::as_str),
        "mergeable_state": pr.get("mergeable_state").and_then(Value::as_str),
        "body": pr.get("body").and_then(Value::as_str).unwrap_or(""),
        "user": pr.pointer("/user/login").and_then(Value::as_str).unwrap_or(""),
        "user_avatar": pr.pointer("/user/avatar_url").and_then(Value::as_str).unwrap_or(""),
        "head_ref": pr.pointer("/head/ref").and_then(Value::as_str).unwrap_or(""),
        "base_ref": pr.pointer("/base/ref").and_then(Value::as_str).unwrap_or(""),
        "additions": pr.get("additions").and_then(Value::as_u64).unwrap_or(0),
        "deletions": pr.get("deletions").and_then(Value::as_u64).unwrap_or(0),
        "changed_files": pr.get("changed_files").and_then(Value::as_u64).unwrap_or(files.len() as u64),
        "commits": pr.get("commits").and_then(Value::as_u64).unwrap_or(0),
        "label_details": map_labels_detailed(&pr),
        "reviewers": reviewers,
        "created_at": pr.get("created_at").and_then(Value::as_str).unwrap_or(""),
        "updated_at": pr.get("updated_at").and_then(Value::as_str).unwrap_or(""),
        "html_url": pr.get("html_url").and_then(Value::as_str).unwrap_or(""),
        "comments": map_comments(comments_res.ok()),
        "files": files,
    }))
}

pub async fn project_github_issue_detail(
    store: &GatewayStore,
    root: &str,
    repo_override: Option<&str>,
    number: u64,
) -> Result<Value, String> {
    let root_owned = root.to_string();
    let discovered = tokio::task::spawn_blocking(move || detect_project_github_repos(&root_owned))
        .await
        .map_err(|e| format!("Failed to inspect git remote: {e}"))?;
    let Some((owner, repo)) = resolve_project_repo(&discovered, repo_override) else {
        return Err("No GitHub repository detected for this project.".to_string());
    };
    let auth = load_auth(store);
    let token_ref = auth.as_ref().map(|a| a.token.as_str());
    let client = http_client()?;

    let issue_url = format!("https://api.github.com/repos/{owner}/{repo}/issues/{number}");
    let comments_url = format!("https://api.github.com/repos/{owner}/{repo}/issues/{number}/comments?per_page=30");

    let (issue_res, comments_res) =
        tokio::join!(gh_get_json(&client, token_ref, &issue_url), gh_get_json(&client, token_ref, &comments_url),);

    let issue = issue_res?;
    let assignees: Vec<String> = issue
        .get("assignees")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|a| a.get("login").and_then(Value::as_str).map(str::to_string)).collect())
        .unwrap_or_default();

    Ok(json!({
        "number": issue.get("number").and_then(Value::as_u64).unwrap_or(number),
        "title": issue.get("title").and_then(Value::as_str).unwrap_or(""),
        "state": issue.get("state").and_then(Value::as_str).unwrap_or("open"),
        "state_reason": issue.get("state_reason").and_then(Value::as_str),
        "body": issue.get("body").and_then(Value::as_str).unwrap_or(""),
        "user": issue.pointer("/user/login").and_then(Value::as_str).unwrap_or(""),
        "user_avatar": issue.pointer("/user/avatar_url").and_then(Value::as_str).unwrap_or(""),
        "label_details": map_labels_detailed(&issue),
        "assignees": assignees,
        "created_at": issue.get("created_at").and_then(Value::as_str).unwrap_or(""),
        "updated_at": issue.get("updated_at").and_then(Value::as_str).unwrap_or(""),
        "closed_at": issue.get("closed_at").and_then(Value::as_str),
        "html_url": issue.get("html_url").and_then(Value::as_str).unwrap_or(""),
        "comments": map_comments(comments_res.ok()),
    }))
}

pub async fn project_github_add_comment(
    store: &GatewayStore,
    root: &str,
    repo_override: Option<&str>,
    number: u64,
    body_text: &str,
) -> Result<Value, String> {
    let body_text = body_text.trim();
    if body_text.is_empty() {
        return Err("Comment body cannot be empty.".to_string());
    }
    let auth = load_auth(store).ok_or_else(|| "GitHub is not connected.".to_string())?;
    let root_owned = root.to_string();
    let discovered = tokio::task::spawn_blocking(move || detect_project_github_repos(&root_owned))
        .await
        .map_err(|e| format!("Failed to inspect git remote: {e}"))?;
    let Some((owner, repo)) = resolve_project_repo(&discovered, repo_override) else {
        return Err("No GitHub repository detected for this project.".to_string());
    };
    let client = http_client()?;
    let url = format!("https://api.github.com/repos/{owner}/{repo}/issues/{number}/comments");
    let resp = client
        .post(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .bearer_auth(&auth.token)
        .json(&json!({ "body": body_text }))
        .send()
        .await
        .map_err(|e| format!("GitHub comment request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API HTTP {} while posting comment", resp.status().as_u16()));
    }
    let c: Value = resp.json().await.map_err(|e| format!("Invalid GitHub comment JSON: {e}"))?;
    Ok(json!({
        "id": c.get("id").and_then(Value::as_u64).unwrap_or(0),
        "user": c.pointer("/user/login").and_then(Value::as_str).unwrap_or(""),
        "user_avatar": c.pointer("/user/avatar_url").and_then(Value::as_str).unwrap_or(""),
        "body": c.get("body").and_then(Value::as_str).unwrap_or(""),
        "created_at": c.get("created_at").and_then(Value::as_str).unwrap_or(""),
        "updated_at": c.get("updated_at").and_then(Value::as_str).unwrap_or(""),
        "html_url": c.get("html_url").and_then(Value::as_str).unwrap_or(""),
    }))
}
