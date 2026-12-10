use super::*;
use crate::store::GatewayStore;
use serde_json::{json, Value};

/// Built-in `eay_github` agent tools exposed automatically when GitHub is connected.
/// Read tools are marked `read_only = true`; write tools (`github_create_issue`, `github_create_pr`)
/// are marked `read_only = false` so `read_only` and `manual_for_writes` policies protect them.
pub fn tools() -> (Vec<Value>, crate::mcp::McpToolIndex) {
    let mut index = crate::mcp::McpToolIndex::default();
    let list_repos_name = index.insert_with(GITHUB_SERVER, "github_list_repos", true);
    let list_prs_name = index.insert_with(GITHUB_SERVER, "github_list_prs", true);
    let list_issues_name = index.insert_with(GITHUB_SERVER, "github_list_issues", true);
    let list_runs_name = index.insert_with(GITHUB_SERVER, "github_list_runs", true);
    let create_issue_name = index.insert_with(GITHUB_SERVER, "github_create_issue", false);
    let create_pr_name = index.insert_with(GITHUB_SERVER, "github_create_pr", false);

    let defs = vec![
        json!({
            "type": "function",
            "function": {
                "name": list_repos_name,
                "description": "List GitHub repositories accessible to the connected account.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Optional substring filter on repo name or description" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": list_prs_name,
                "description": "List pull requests for a GitHub repository. Defaults to the current project's GitHub remote if `repo` is omitted.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "repo": { "type": "string", "description": "Repository slug `owner/repo` (optional if project has a GitHub origin)" },
                        "state": { "type": "string", "enum": ["open", "closed", "all"], "description": "PR state filter (default: open)" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": list_issues_name,
                "description": "List issues for a GitHub repository. Defaults to the current project's GitHub remote if `repo` is omitted.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "repo": { "type": "string", "description": "Repository slug `owner/repo` (optional if project has a GitHub origin)" },
                        "state": { "type": "string", "enum": ["open", "closed", "all"], "description": "Issue state filter (default: open)" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": list_runs_name,
                "description": "List recent GitHub Actions workflow runs (CI status) for a repository.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "repo": { "type": "string", "description": "Repository slug `owner/repo` (optional if project has a GitHub origin)" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": create_issue_name,
                "description": "Create a new GitHub issue in a repository.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "repo": { "type": "string", "description": "Repository slug `owner/repo` (optional if project has a GitHub origin)" },
                        "title": { "type": "string", "description": "Issue title" },
                        "body": { "type": "string", "description": "Markdown issue body" },
                        "labels": { "type": "array", "items": { "type": "string" }, "description": "Optional label names" }
                    },
                    "required": ["title"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": create_pr_name,
                "description": "Create a new GitHub pull request.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "repo": { "type": "string", "description": "Repository slug `owner/repo` (optional if project has a GitHub origin)" },
                        "title": { "type": "string", "description": "Pull request title" },
                        "head": { "type": "string", "description": "Source branch name" },
                        "base": { "type": "string", "description": "Target branch name (default: main)" },
                        "body": { "type": "string", "description": "Markdown PR description" },
                        "draft": { "type": "boolean", "description": "Create as draft PR (default: false)" }
                    },
                    "required": ["title", "head"]
                }
            }
        }),
    ];

    (defs, index)
}

pub(super) async fn resolve_tool_repo(args: &Value, project_root: Option<&str>) -> Result<(String, String), String> {
    if let Some(slug) = args.get("repo").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if !is_valid_repo_slug(slug) {
            return Err("Invalid `repo` argument. Expected `owner/repo`.".to_string());
        }
        let mut parts = slug.split('/');
        let owner = parts.next().unwrap_or_default().to_string();
        let repo = parts.next().unwrap_or_default().to_string();
        return Ok((owner, repo));
    }
    if let Some(root) = project_root {
        let root_owned = root.to_string();
        if let Ok(Some(found)) = tokio::task::spawn_blocking(move || detect_project_github_repo(&root_owned)).await {
            return Ok(found);
        }
    }
    Err("No `repo` specified and no GitHub origin remote detected in the active project.".to_string())
}

pub async fn call_tool(store: &GatewayStore, project_root: Option<&str>, tool_name: &str, args: &Value) -> String {
    let Some(auth) = load_auth(store) else {
        return "GitHub is not connected. Connect GitHub in Project Details -> GitHub first.".to_string();
    };
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return format!("GitHub error: {e}"),
    };

    match tool_name {
        "github_list_repos" => {
            let query = args.get("query").and_then(Value::as_str);
            match list_repos(store, query, 1).await {
                Ok(repos) => serde_json::to_string_pretty(&repos).unwrap_or_else(|_| "[]".to_string()),
                Err(e) => format!("GitHub error: {e}"),
            }
        }
        "github_list_prs" => {
            let (owner, repo) = match resolve_tool_repo(args, project_root).await {
                Ok(pair) => pair,
                Err(e) => return format!("GitHub error: {e}"),
            };
            let state = args.get("state").and_then(Value::as_str).unwrap_or("open");
            let url = format!("https://api.github.com/repos/{owner}/{repo}/pulls?state={state}&per_page=15");
            match gh_get_json(&client, Some(&auth.token), &url).await {
                Ok(val) => {
                    let compact: Vec<Value> = val
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|pr| {
                            json!({
                                "number": pr.get("number"),
                                "title": pr.get("title"),
                                "state": pr.get("state"),
                                "draft": pr.get("draft"),
                                "user": pr.pointer("/user/login"),
                                "head": pr.pointer("/head/ref"),
                                "base": pr.pointer("/base/ref"),
                                "url": pr.get("html_url"),
                            })
                        })
                        .collect();
                    serde_json::to_string_pretty(&compact).unwrap_or_else(|_| "[]".to_string())
                }
                Err(e) => format!("GitHub error: {e}"),
            }
        }
        "github_list_issues" => {
            let (owner, repo) = match resolve_tool_repo(args, project_root).await {
                Ok(pair) => pair,
                Err(e) => return format!("GitHub error: {e}"),
            };
            let state = args.get("state").and_then(Value::as_str).unwrap_or("open");
            let url = format!("https://api.github.com/repos/{owner}/{repo}/issues?state={state}&per_page=20");
            match gh_get_json(&client, Some(&auth.token), &url).await {
                Ok(val) => {
                    let compact: Vec<Value> = val
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|i| i.get("pull_request").is_none())
                        .map(|i| {
                            json!({
                                "number": i.get("number"),
                                "title": i.get("title"),
                                "state": i.get("state"),
                                "user": i.pointer("/user/login"),
                                "comments": i.get("comments"),
                                "url": i.get("html_url"),
                            })
                        })
                        .collect();
                    serde_json::to_string_pretty(&compact).unwrap_or_else(|_| "[]".to_string())
                }
                Err(e) => format!("GitHub error: {e}"),
            }
        }
        "github_list_runs" => {
            let (owner, repo) = match resolve_tool_repo(args, project_root).await {
                Ok(pair) => pair,
                Err(e) => return format!("GitHub error: {e}"),
            };
            let url = format!("https://api.github.com/repos/{owner}/{repo}/actions/runs?per_page=10");
            match gh_get_json(&client, Some(&auth.token), &url).await {
                Ok(val) => {
                    let compact: Vec<Value> = val
                        .get("workflow_runs")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|r| {
                            json!({
                                "id": r.get("id"),
                                "name": r.get("name"),
                                "title": r.get("display_title"),
                                "status": r.get("status"),
                                "conclusion": r.get("conclusion"),
                                "branch": r.get("head_branch"),
                                "url": r.get("html_url"),
                            })
                        })
                        .collect();
                    serde_json::to_string_pretty(&compact).unwrap_or_else(|_| "[]".to_string())
                }
                Err(e) => format!("GitHub error: {e}"),
            }
        }
        "github_create_issue" => {
            let (owner, repo) = match resolve_tool_repo(args, project_root).await {
                Ok(pair) => pair,
                Err(e) => return format!("GitHub error: {e}"),
            };
            let title = args.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if title.is_empty() {
                return "GitHub error: `title` is required.".to_string();
            }
            let mut payload = json!({ "title": title });
            if let Some(body) = args.get("body").and_then(Value::as_str) {
                payload["body"] = json!(body);
            }
            if let Some(labels) = args.get("labels").and_then(Value::as_array) {
                payload["labels"] = Value::Array(labels.clone());
            }
            let url = format!("https://api.github.com/repos/{owner}/{repo}/issues");
            match client
                .post(&url)
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .bearer_auth(&auth.token)
                .json(&payload)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                    Ok(v) => format!(
                        "Created issue #{}: {}",
                        v.get("number").and_then(Value::as_u64).unwrap_or(0),
                        v.get("html_url").and_then(Value::as_str).unwrap_or("")
                    ),
                    Err(e) => format!("Issue created, but response parse failed: {e}"),
                },
                Ok(resp) => format!("GitHub error creating issue: HTTP {}", resp.status().as_u16()),
                Err(e) => format!("GitHub error creating issue: {e}"),
            }
        }
        "github_create_pr" => {
            let (owner, repo) = match resolve_tool_repo(args, project_root).await {
                Ok(pair) => pair,
                Err(e) => return format!("GitHub error: {e}"),
            };
            let title = args.get("title").and_then(Value::as_str).unwrap_or("").trim();
            let head = args.get("head").and_then(Value::as_str).unwrap_or("").trim();
            if title.is_empty() || head.is_empty() {
                return "GitHub error: `title` and `head` branch are required.".to_string();
            }
            let base = args.get("base").and_then(Value::as_str).unwrap_or("main");
            let draft = args.get("draft").and_then(Value::as_bool).unwrap_or(false);
            let mut payload = json!({ "title": title, "head": head, "base": base, "draft": draft });
            if let Some(body) = args.get("body").and_then(Value::as_str) {
                payload["body"] = json!(body);
            }
            let url = format!("https://api.github.com/repos/{owner}/{repo}/pulls");
            match client
                .post(&url)
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .bearer_auth(&auth.token)
                .json(&payload)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                    Ok(v) => format!(
                        "Created PR #{}: {}",
                        v.get("number").and_then(Value::as_u64).unwrap_or(0),
                        v.get("html_url").and_then(Value::as_str).unwrap_or("")
                    ),
                    Err(e) => format!("PR created, but response parse failed: {e}"),
                },
                Ok(resp) => format!("GitHub error creating PR: HTTP {}", resp.status().as_u16()),
                Err(e) => format!("GitHub error creating PR: {e}"),
            }
        }
        other => format!("Unknown eay_github tool: {other}"),
    }
}
