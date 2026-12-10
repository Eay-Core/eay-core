//! GitHub integration for `eay-core`: encrypted token storage (OAuth Device Flow, `gh` CLI import,
//! or PAT), repository listing/cloning, and per-project PR / Issue / GitHub Actions inspection.

use crate::store::GatewayStore;
use serde_json::{json, Value};

mod auth;
mod project;
mod repos;
mod tools;
pub use auth::*;
pub use project::*;
pub use repos::*;
pub use tools::*;

const SETTING_KEY: &str = "github_integration_v1";
const USER_AGENT: &str = "eay-core/0.10";
pub const GITHUB_SERVER: &str = "eay_github";
/// Official public Client ID for the EAY Workspace GitHub App (`https://github.com/apps/eay-workspace`).
/// Device Flow uses only the public Client ID (no client secret). Overridable via `EAY_GITHUB_CLIENT_ID`.
pub const DEFAULT_GITHUB_CLIENT_ID: &str = "Iv23liajgjoolPxE6SEx";

pub fn is_connected(store: &GatewayStore) -> bool {
    load_auth(store).is_some()
}

pub fn get_stored_token(store: &GatewayStore) -> Option<String> {
    load_auth(store).map(|a| a.token)
}

/// Creates a GitHub Pull Request on `owner/repo` using the stored GitHub integration token.
pub async fn create_pull_request(
    store: &GatewayStore,
    owner_repo: &str,
    title: &str,
    body: Option<&str>,
    head: &str,
    base: &str,
    draft: bool,
) -> Result<Value, String> {
    let auth = load_auth(store).ok_or_else(|| "GitHub is not connected. Connect GitHub in Settings or /github first.".to_string())?;
    let client = http_client()?;
    let mut payload = json!({
        "title": title,
        "head": head,
        "base": base,
        "draft": draft,
    });
    if let Some(b) = body.filter(|s| !s.trim().is_empty()) {
        payload["body"] = json!(b);
    }
    let url = format!("https://api.github.com/repos/{owner_repo}/pulls");
    let resp = client
        .post(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .bearer_auth(&auth.token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("GitHub API request failed: {e}"))?;
    let status = resp.status();
    let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let msg = val.get("message").and_then(Value::as_str).unwrap_or("Failed to create pull request");
        let detail = val
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|e| e.get("message").and_then(Value::as_str))
            .unwrap_or("");
        return if detail.is_empty() {
            Err(format!("GitHub PR error (HTTP {}): {msg}", status.as_u16()))
        } else {
            Err(format!("GitHub PR error (HTTP {}): {msg} ({detail})", status.as_u16()))
        };
    }
    Ok(json!({
        "number": val.get("number").and_then(Value::as_u64).unwrap_or(0),
        "html_url": val.get("html_url").and_then(Value::as_str).unwrap_or(""),
        "state": val.get("state").and_then(Value::as_str).unwrap_or("open"),
        "draft": val.get("draft").and_then(Value::as_bool).unwrap_or(draft),
        "head": head,
        "base": base,
        "repo": owner_repo,
    }))
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

/// Optional 2-way GitHub Issues synchronization for project tasks (`#39`).
/// Supports `direction`: `"push"` | `"pull"` | `"both"`, and optional `repo_override` (`owner/repo`).
pub async fn sync_project_tasks(
    store: &GatewayStore,
    project_id: &str,
    project_root: Option<&str>,
    direction: &str,
    repo_override: Option<&str>,
    target_repo: Option<&str>,
) -> Result<Value, String> {
    let auth = load_auth(store).ok_or_else(|| "GitHub is not connected. Connect GitHub in Settings or /github first.".to_string())?;
    let client = http_client()?;

    let (owner, repo) = if let Some(raw) = repo_override.map(str::trim).filter(|s| !s.is_empty()) {
        let mut parts = raw.splitn(2, '/');
        match (parts.next(), parts.next()) {
            (Some(o), Some(r)) if !o.is_empty() && !r.is_empty() => (o.to_string(), r.to_string()),
            _ => return Err(format!("Invalid GitHub repo '{raw}' (expected owner/repo)")),
        }
    } else if let Some(root) = project_root {
        let root_owned = root.to_string();
        tokio::task::spawn_blocking(move || detect_project_github_repo(&root_owned))
            .await
            .map_err(|e| format!("Failed to inspect git remote: {e}"))?
            .ok_or_else(|| "Could not detect a GitHub remote in this project folder. Pass `repo: \"owner/repo\"` explicitly.".to_string())?
    } else {
        return Err("Project has no folder and no `repo` was provided.".into());
    };

    let repo_full = format!("{owner}/{repo}");
    let do_push = matches!(direction, "push" | "both");
    let do_pull = matches!(direction, "pull" | "both");

    let mut pushed = 0usize;
    let mut closed_remote = 0usize;
    let mut pulled = 0usize;
    let mut updated_local = 0usize;
    let mut deleted_local = 0usize;

    let target_repo_clean = target_repo.map(str::trim).filter(|s| !s.is_empty() && *s != ".");
    if do_push {
        let tasks = store.list_tasks(project_id)?;
        for task in tasks {
            if let Some(tr) = target_repo_clean {
                if task.target_repo.as_deref() != Some(tr) {
                    continue;
                }
            }
            if let Some(num) = task.github_issue_number {
                if task.github_repo.as_deref() == Some(repo_full.as_str()) && task.status == "done" {
                    let url = format!("https://api.github.com/repos/{owner}/{repo}/issues/{num}");
                    if let Ok(resp) = client
                        .patch(&url)
                        .bearer_auth(&auth.token)
                        .header("Accept", "application/vnd.github+json")
                        .header("X-GitHub-Api-Version", "2022-11-28")
                        .json(&json!({ "state": "closed" }))
                        .send()
                        .await
                    {
                        if resp.status().is_success() {
                            let _ = store.set_task_github_link(project_id, &task.id, &repo_full, num);
                            closed_remote += 1;
                        }
                    }
                }
            } else if task.status != "cancelled" {
                let mut body = task.description.clone();
                if !task.acceptance_criteria.is_empty() {
                    body.push_str("\n\n## Acceptance Criteria\n");
                    for ac in &task.acceptance_criteria {
                        body.push_str(&format!("- [{}] {}\n", if ac.done { "x" } else { " " }, ac.text));
                    }
                }
                let url = format!("https://api.github.com/repos/{owner}/{repo}/issues");
                let resp = client
                    .post(&url)
                    .bearer_auth(&auth.token)
                    .header("Accept", "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28")
                    .json(&json!({
                        "title": format!("[{}] {}", task.key, task.title),
                        "body": body,
                        "labels": task.labels,
                    }))
                    .send()
                    .await
                    .map_err(|e| format!("GitHub issue create failed: {e}"))?;
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(num) = v["number"].as_i64() {
                            let _ = store.set_task_github_link(project_id, &task.id, &repo_full, num);
                            pushed += 1;
                        }
                    }
                }
            }
        }
    }

    if do_pull {
        let url = format!("https://api.github.com/repos/{owner}/{repo}/issues?state=all&per_page=100");
        let issues = gh_get_json(&client, Some(&auth.token), &url).await?;
        let mut seen_remote_numbers = std::collections::HashSet::<i64>::new();
        for item in issues.as_array().into_iter().flatten() {
            if item.get("pull_request").is_some() {
                continue;
            }
            let Some(num) = item["number"].as_i64() else { continue };
            seen_remote_numbers.insert(num);
            let title = item["title"].as_str().unwrap_or("").trim();
            if title.is_empty() {
                continue;
            }
            let state = item["state"].as_str().unwrap_or("open");
            let body = item["body"].as_str().unwrap_or("").trim().to_string();
            let labels: Vec<String> =
                item["labels"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str().map(String::from)).collect();

            if let Some(existing) = store.find_task_by_github_issue(project_id, &repo_full, num) {
                let desired_status = if state == "closed" { Some("done".to_string()) } else { None };
                if desired_status.as_deref() == Some("done") && existing.status != "done" {
                    let _ = store.update_task(
                        project_id,
                        &existing.id,
                        &crate::store::UpdateTaskPatch { status: desired_status, ..Default::default() },
                    );
                    updated_local += 1;
                }
            } else {
                let status = if state == "closed" { "done" } else { "ready" };
                if let Ok(created) = store.create_task(
                    project_id,
                    &crate::store::CreateTaskInput {
                        title: title.to_string(),
                        description: body,
                        status: Some(status.to_string()),
                        labels,
                        target_repo: target_repo_clean.map(String::from),
                        ..Default::default()
                    },
                ) {
                    let _ = store.set_task_github_link(project_id, &created.id, &repo_full, num);
                    pulled += 1;
                }
            }
        }

        // Reconcile linked local tasks that were deleted on GitHub (HTTP 404 / 410 Gone)
        if let Ok(local_tasks) = store.list_tasks(project_id) {
            for task in local_tasks {
                if task.github_repo.as_deref() != Some(repo_full.as_str()) {
                    continue;
                }
                let Some(num) = task.github_issue_number else { continue };
                if seen_remote_numbers.contains(&num) {
                    continue;
                }
                let check_url = format!("https://api.github.com/repos/{owner}/{repo}/issues/{num}");
                if let Ok(resp) = client
                    .get(&check_url)
                    .bearer_auth(&auth.token)
                    .header("Accept", "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28")
                    .send()
                    .await
                {
                    let code = resp.status().as_u16();
                    if (code == 404 || code == 410) && store.delete_task(project_id, &task.id).unwrap_or(false) {
                        deleted_local += 1;
                    }
                }
            }
        }
    }

    Ok(json!({
        "repo": repo_full,
        "direction": direction,
        "pushed": pushed,
        "closed": closed_remote,
        "closed_remote": closed_remote,
        "pulled": pulled,
        "updated_local": updated_local,
        "deleted_local": deleted_local,
    }))
}

#[cfg(test)]
mod tests;
