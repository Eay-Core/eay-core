//! GitHub integration for `eay-core`: encrypted token storage (OAuth Device Flow, `gh` CLI import,
//! or PAT), repository listing/cloning, and per-project PR / Issue / GitHub Actions inspection.

use crate::store::GatewayStore;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredGitHubAuth {
    token: String,
    login: String,
    name: Option<String>,
    avatar_url: Option<String>,
    auth_method: String,
    scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubStatus {
    pub connected: bool,
    pub login: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub auth_method: Option<String>,
    pub scopes: Vec<String>,
    pub client_id_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceFlowStart {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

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

fn default_client_id() -> Option<String> {
    if let Ok(env_id) = std::env::var("EAY_GITHUB_CLIENT_ID") {
        let trimmed = env_id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    Some(DEFAULT_GITHUB_CLIENT_ID.to_string())
}

fn resolve_client_id(override_id: Option<&str>) -> Result<String, String> {
    if let Some(id) = override_id.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(id.to_string());
    }
    default_client_id().ok_or_else(|| {
        "GitHub OAuth Client ID is not configured. Set EAY_GITHUB_CLIENT_ID, pass a client_id, or use Import from gh CLI / Personal Access Token.".to_string()
    })
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

fn load_auth(store: &GatewayStore) -> Option<StoredGitHubAuth> {
    let raw = store.get_setting(SETTING_KEY)?;
    if raw.trim().is_empty() {
        return None;
    }
    let decrypted = store.cipher.decrypt(&raw).ok()?;
    serde_json::from_str::<StoredGitHubAuth>(&decrypted).ok()
}

fn save_auth(store: &GatewayStore, auth: &StoredGitHubAuth) -> Result<(), String> {
    let json_str = serde_json::to_string(auth).map_err(|e| format!("Failed to serialize GitHub auth: {e}"))?;
    let encrypted = store.cipher.encrypt(&json_str)?;
    store.set_setting(SETTING_KEY, &encrypted)
}

pub fn disconnect(store: &GatewayStore) -> Result<(), String> {
    store.set_setting(SETTING_KEY, "")
}

pub fn status(store: &GatewayStore) -> GitHubStatus {
    let client_id_configured = default_client_id().is_some();
    match load_auth(store) {
        Some(auth) => GitHubStatus {
            connected: true,
            login: Some(auth.login),
            name: auth.name,
            avatar_url: auth.avatar_url,
            auth_method: Some(auth.auth_method),
            scopes: auth.scopes,
            client_id_configured,
        },
        None => GitHubStatus {
            connected: false,
            login: None,
            name: None,
            avatar_url: None,
            auth_method: None,
            scopes: Vec::new(),
            client_id_configured,
        },
    }
}

pub async fn connect_with_token(store: &GatewayStore, token: &str, auth_method: &str) -> Result<GitHubStatus, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("GitHub token cannot be empty.".to_string());
    }
    let client = http_client()?;
    let resp = client
        .get("https://api.github.com/user")
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("Failed to reach GitHub API: {e}"))?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        return Err(format!("GitHub rejected the token (HTTP {code}). Check token validity and scopes."));
    }

    let scopes: Vec<String> = resp
        .headers()
        .get("x-oauth-scopes")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    let body: Value = resp.json().await.map_err(|e| format!("Invalid GitHub user response: {e}"))?;
    let login = body.get("login").and_then(Value::as_str).ok_or_else(|| "GitHub response missing login field.".to_string())?.to_string();
    let name = body.get("name").and_then(Value::as_str).map(str::to_string);
    let avatar_url = body.get("avatar_url").and_then(Value::as_str).map(str::to_string);

    let stored = StoredGitHubAuth { token: token.to_string(), login, name, avatar_url, auth_method: auth_method.to_string(), scopes };
    save_auth(store, &stored)?;
    Ok(status(store))
}

pub async fn import_from_gh_cli(store: &GatewayStore) -> Result<GitHubStatus, String> {
    let output = tokio::task::spawn_blocking(|| Command::new("gh").args(["auth", "token"]).output())
        .await
        .map_err(|e| format!("Failed to invoke gh CLI: {e}"))?
        .map_err(|e| format!("GitHub CLI (gh) not found or failed to run: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "GitHub CLI is not signed in. Run `gh auth login` first.".to_string()
        } else {
            format!("gh auth token failed: {stderr}")
        });
    }

    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    connect_with_token(store, &token, "gh_cli").await
}

pub async fn start_device_flow(client_id_override: Option<&str>) -> Result<DeviceFlowStart, String> {
    let client_id = resolve_client_id(client_id_override)?;
    let client = http_client()?;
    let resp = client
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .form(&[("client_id", client_id.as_str())])
        .send()
        .await
        .map_err(|e| format!("Failed to start GitHub Device Flow: {e}"))?;

    let body: Value = resp.json().await.map_err(|e| format!("Invalid GitHub device response: {e}"))?;
    if let Some(err) = body.get("error_description").or_else(|| body.get("error")).and_then(Value::as_str) {
        return Err(format!("GitHub Device Flow error: {err}"));
    }

    Ok(DeviceFlowStart {
        device_code: body.get("device_code").and_then(Value::as_str).unwrap_or_default().to_string(),
        user_code: body.get("user_code").and_then(Value::as_str).unwrap_or_default().to_string(),
        verification_uri: body.get("verification_uri").and_then(Value::as_str).unwrap_or("https://github.com/login/device").to_string(),
        expires_in: body.get("expires_in").and_then(Value::as_u64).unwrap_or(900),
        interval: body.get("interval").and_then(Value::as_u64).unwrap_or(5),
    })
}

pub async fn poll_device_flow(store: &GatewayStore, client_id_override: Option<&str>, device_code: &str) -> Result<Value, String> {
    let client_id = resolve_client_id(client_id_override)?;
    let client = http_client()?;
    let resp = client
        .post("https://github.com/login/oauth/access_token")
        .header("Accept", "application/json")
        .form(&[
            ("client_id", client_id.as_str()),
            ("device_code", device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
        .send()
        .await
        .map_err(|e| format!("Failed to poll GitHub Device Flow: {e}"))?;

    let body: Value = resp.json().await.map_err(|e| format!("Invalid GitHub poll response: {e}"))?;
    if let Some(token) = body.get("access_token").and_then(Value::as_str) {
        let st = connect_with_token(store, token, "oauth_device").await?;
        return Ok(json!({ "status": "connected", "github": st }));
    }

    let err_code = body.get("error").and_then(Value::as_str).unwrap_or("authorization_pending");
    match err_code {
        "authorization_pending" => Ok(json!({ "status": "pending" })),
        "slow_down" => Ok(json!({ "status": "slow_down", "interval": body.get("interval").and_then(Value::as_u64).unwrap_or(10) })),
        "expired_token" => Err("Device code expired. Start sign-in again.".to_string()),
        "access_denied" => Err("Authorization was cancelled on GitHub.".to_string()),
        other => Err(format!("GitHub OAuth error: {other}")),
    }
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

fn is_valid_repo_slug(full_name: &str) -> bool {
    let mut parts = full_name.split('/');
    let Some(owner) = parts.next() else { return false };
    let Some(repo) = parts.next() else { return false };
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        return false;
    }
    let valid_part = |p: &str| p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && !p.starts_with('.');
    valid_part(owner) && valid_part(repo)
}

fn expand_tilde(path_str: &str) -> PathBuf {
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

/// Parses `owner/repo` from HTTPS, SSH, or credentialed GitHub remote URLs.
pub fn parse_github_remote(remote_url: &str) -> Option<(String, String)> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    let path = if let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")).or_else(|| lower.strip_prefix("git://")) {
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
    } else if let Some(idx) = lower.find("github.com:") {
        &trimmed[idx + "github.com:".len()..]
    } else {
        return None;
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
fn detect_github_from_git_config(root: &Path) -> Option<(String, String)> {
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
            current_remote = t
                .strip_prefix("[remote \"")
                .and_then(|r| r.strip_suffix("\"]"))
                .map(|s| s.to_string());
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

fn detect_project_github_repo(root: &str) -> Option<(String, String)> {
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

async fn gh_get_json(client: &reqwest::Client, token: Option<&str>, url: &str) -> Result<Value, String> {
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

fn resolve_project_repo(discovered: &[(String, String, String)], repo_override: Option<&str>) -> Option<(String, String)> {
    if let Some(wanted) = repo_override.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((_, o, r)) = discovered.iter().find(|(_, o, r)| format!("{o}/{r}").eq_ignore_ascii_case(wanted)) {
            return Some((o.clone(), r.clone()));
        }
    }
    discovered.first().map(|(_, o, r)| (o.clone(), r.clone()))
}

fn map_labels_detailed(item: &Value) -> Vec<Value> {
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

fn map_comments(raw: Option<Value>) -> Vec<Value> {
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

async fn resolve_tool_repo(args: &Value, project_root: Option<&str>) -> Result<(String, String), String> {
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
mod tests {
    use super::{is_valid_repo_slug, parse_github_remote};

    #[test]
    fn parses_https_and_ssh_github_remotes() {
        assert_eq!(parse_github_remote("https://github.com/Eay-Core/eay-core.git"), Some(("Eay-Core".into(), "eay-core".into())));
        assert_eq!(parse_github_remote("git@github.com:nannndev/eay-workspace.git"), Some(("nannndev".into(), "eay-workspace".into())));
        assert_eq!(parse_github_remote("ssh://git@github.com/Eay-Core/site"), Some(("Eay-Core".into(), "site".into())));
        assert_eq!(parse_github_remote("https://gitlab.com/org/repo.git"), None);
    }

    #[test]
    fn validates_repo_slugs_strictly() {
        assert!(is_valid_repo_slug("Eay-Core/eay-core"));
        assert!(is_valid_repo_slug("nannndev/eay-workspace"));
        assert!(!is_valid_repo_slug("../evil/repo"));
        assert!(!is_valid_repo_slug("owner/repo/extra"));
        assert!(!is_valid_repo_slug("owner/.hidden"));
    }
}
