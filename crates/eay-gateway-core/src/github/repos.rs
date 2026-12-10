use super::*;
use crate::store::GatewayStore;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRepoSummary {
    pub id: u64,
    pub name: String,
    pub full_name: String,
    pub private: bool,
    pub description: Option<String>,
    pub html_url: String,
    pub clone_url: String,
    pub default_branch: String,
    pub updated_at: String,
    pub language: Option<String>,
    pub stargazers_count: u64,
}

pub async fn list_repos(store: &GatewayStore, query: Option<&str>, page: u32) -> Result<Vec<GitHubRepoSummary>, String> {
    let auth = load_auth(store).ok_or_else(|| "GitHub is not connected yet.".to_string())?;
    let client = http_client()?;
    let url = format!(
        "https://api.github.com/user/repos?sort=updated&per_page=60&page={}&affiliation=owner,collaborator,organization_member",
        page.max(1)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .bearer_auth(&auth.token)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch GitHub repositories: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub API error (HTTP {}) while listing repositories.", resp.status().as_u16()));
    }

    let raw: Vec<Value> = resp.json().await.map_err(|e| format!("Invalid repositories payload: {e}"))?;
    let q = query.map(|s| s.trim().to_lowercase()).unwrap_or_default();

    let repos = raw
        .into_iter()
        .filter_map(|r| {
            let full_name = r.get("full_name")?.as_str()?.to_string();
            let name = r.get("name")?.as_str()?.to_string();
            let description = r.get("description").and_then(Value::as_str).map(str::to_string);
            if !q.is_empty() && !full_name.to_lowercase().contains(&q) && !description.as_deref().unwrap_or("").to_lowercase().contains(&q)
            {
                return None;
            }
            Some(GitHubRepoSummary {
                id: r.get("id").and_then(Value::as_u64).unwrap_or(0),
                name,
                full_name,
                private: r.get("private").and_then(Value::as_bool).unwrap_or(false),
                description,
                html_url: r.get("html_url").and_then(Value::as_str).unwrap_or_default().to_string(),
                clone_url: r.get("clone_url").and_then(Value::as_str).unwrap_or_default().to_string(),
                default_branch: r.get("default_branch").and_then(Value::as_str).unwrap_or("main").to_string(),
                updated_at: r.get("updated_at").and_then(Value::as_str).unwrap_or_default().to_string(),
                language: r.get("language").and_then(Value::as_str).map(str::to_string),
                stargazers_count: r.get("stargazers_count").and_then(Value::as_u64).unwrap_or(0),
            })
        })
        .collect();

    Ok(repos)
}

pub(super) fn is_valid_repo_slug(full_name: &str) -> bool {
    let mut parts = full_name.split('/');
    let Some(owner) = parts.next() else { return false };
    let Some(repo) = parts.next() else { return false };
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        return false;
    }
    let valid_part = |p: &str| p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && !p.starts_with('.');
    valid_part(owner) && valid_part(repo)
}

pub(super) fn expand_tilde(path_str: &str) -> PathBuf {
    if let Some(rest) = path_str.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path_str)
}

pub async fn clone_repo(
    store: &GatewayStore,
    full_name: &str,
    destination_parent: &str,
    folder_name: Option<&str>,
) -> Result<String, String> {
    let full_name = full_name.trim();
    if !is_valid_repo_slug(full_name) {
        return Err("Invalid repository name. Expected `owner/repo`.".to_string());
    }
    let auth = load_auth(store).ok_or_else(|| "GitHub is not connected yet.".to_string())?;

    let parent = expand_tilde(destination_parent.trim());
    if !parent.is_absolute() {
        return Err("Destination folder must be an absolute path.".to_string());
    }
    std::fs::create_dir_all(&parent).map_err(|e| format!("Failed to prepare parent directory: {e}"))?;

    let default_name = full_name.split('/').nth(1).unwrap_or("repo");
    let target_name = folder_name.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(default_name);
    if target_name.contains('/') || target_name.contains('\\') || target_name == ".." || target_name == "." {
        return Err("Invalid target folder name.".to_string());
    }

    let dest = parent.join(target_name);
    if dest.exists() {
        return Err(format!("Destination folder already exists: {}", dest.display()));
    }

    let clone_url = format!("https://github.com/{full_name}.git");
    let basic = BASE64.encode(format!("x-access-token:{}", auth.token));
    let header_arg = format!("http.extraheader=AUTHORIZATION: basic {basic}");
    let dest_clone = dest.clone();

    let output =
        tokio::task::spawn_blocking(move || Command::new("git").args(["-c", &header_arg, "clone", &clone_url]).arg(&dest_clone).output())
            .await
            .map_err(|e| format!("Failed to run git clone: {e}"))?
            .map_err(|e| format!("git binary not available: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git clone failed: {stderr}"));
    }

    let canonical = dest.canonicalize().unwrap_or(dest);
    Ok(canonical.to_string_lossy().to_string())
}
