//! The skills.sh marketplace: browse and search listings, download a `SKILL.md` from its GitHub repo.

use super::{normalize_name, parse_frontmatter};
use crate::engine::{ChatError, GatewayEngine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
struct RepoStats {
    stars: u64,
    forks: u64,
    watchers: u64,
    description: Option<String>,
    pushed_at: Option<String>,
    default_branch: Option<String>,
    github_url: String,
}

type RepoStatsCache = Mutex<HashMap<String, (Instant, Option<RepoStats>)>>;
/// Listings by query, with the total the marketplace reported for it.
type MarketplaceQueryCache = Mutex<HashMap<String, (Instant, Vec<Value>, usize)>>;

fn repo_stats_cache() -> &'static RepoStatsCache {
    static CACHE: OnceLock<RepoStatsCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn marketplace_query_cache() -> &'static MarketplaceQueryCache {
    static CACHE: OnceLock<MarketplaceQueryCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const REPO_STATS_TTL: Duration = Duration::from_secs(900);
const QUERY_CACHE_TTL: Duration = Duration::from_secs(300);

async fn fetch_repo_stats(engine: GatewayEngine, source: String) -> (String, Option<RepoStats>) {
    if let Ok(guard) = repo_stats_cache().lock() {
        if let Some((ts, cached)) = guard.get(&source) {
            if ts.elapsed() < REPO_STATS_TTL {
                return (source, cached.clone());
            }
        }
    }

    let url = format!("https://ungh.cc/repos/{source}");
    let stats = match engine.http_client.get(&url).header("User-Agent", "eay-gateway/0.6").timeout(Duration::from_secs(3)).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(v) => v.get("repo").map(|r| RepoStats {
                stars: r.get("stars").and_then(Value::as_u64).unwrap_or(0),
                forks: r.get("forks").and_then(Value::as_u64).unwrap_or(0),
                watchers: r.get("watchers").and_then(Value::as_u64).unwrap_or(0),
                description: r.get("description").and_then(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                pushed_at: r.get("pushedAt").and_then(Value::as_str).map(String::from),
                default_branch: r.get("defaultBranch").and_then(Value::as_str).map(String::from),
                github_url: format!("https://github.com/{source}"),
            }),
            Err(_) => None,
        },
        _ => None,
    };

    if let Ok(mut guard) = repo_stats_cache().lock() {
        if guard.len() > 400 {
            guard.retain(|_, (ts, _)| ts.elapsed() < REPO_STATS_TTL);
        }
        guard.insert(source.clone(), (Instant::now(), stats.clone()));
    }

    (source, stats)
}

#[derive(Debug, Default, Deserialize)]
pub struct SearchParams {
    pub q: Option<String>,
    pub view: Option<String>,
    pub official: Option<bool>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

/// A `SKILL.md` downloaded from GitHub, ready to save.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteSkill {
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub raw: String,
    pub source: String,
    pub source_url: String,
    pub github_url: String,
    pub path: String,
}

pub fn is_safe_repo(source: &str) -> bool {
    let mut parts = source.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok_seg = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && !s.contains("..")
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    };
    ok_seg(owner) && ok_seg(repo)
}

fn is_safe_skill_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// One page of marketplace skills: a search when `q` is set, else a leaderboard.
pub async fn search(engine: &GatewayEngine, query: &SearchParams) -> Result<Value, ChatError> {
    let raw_q = query.q.as_deref().unwrap_or("").trim();
    let official_only = query.official.unwrap_or(false);
    let view = match query.view.as_deref().map(str::trim) {
        Some("trending") => "trending",
        Some("hot") => "hot",
        Some("all-time") => "all-time",
        Some("search") => "search",
        _ if !raw_q.is_empty() => "search",
        _ => "all-time",
    };
    let use_leaderboard = raw_q.is_empty() && matches!(view, "all-time" | "trending" | "hot");
    let limit = query.limit.unwrap_or(20).clamp(1, 50);
    let offset = query.offset.unwrap_or(0);
    let leaderboard_page = if use_leaderboard { offset / 200 } else { 0 };
    let cache_key = if use_leaderboard {
        format!("lb:{view}:{leaderboard_page}")
    } else {
        let effective_q = if raw_q.is_empty() { "best" } else { raw_q };
        format!("q:{}", effective_q.to_lowercase())
    };

    let cached_all = marketplace_query_cache()
        .lock()
        .ok()
        .and_then(|g| g.get(&cache_key).filter(|(ts, ..)| ts.elapsed() < QUERY_CACHE_TTL).map(|(_, items, total)| (items.clone(), *total)));

    let (all_skills, upstream_total) = if let Some(cached) = cached_all {
        cached
    } else {
        let res = if use_leaderboard {
            let url = format!("https://skills.sh/api/skills/{view}/{leaderboard_page}");
            engine
                .http_client
                .get(&url)
                .header("User-Agent", "eay-gateway/0.7")
                .timeout(std::time::Duration::from_secs(12))
                .send()
                .await
                .map_err(|e| ChatError::BadGateway(format!("Failed to reach skills.sh: {e}")))?
        } else {
            let effective_q = if raw_q.is_empty() { "best" } else { raw_q };
            engine
                .http_client
                .get("https://skills.sh/api/search")
                .query(&[("q", effective_q), ("limit", "100")])
                .header("User-Agent", "eay-gateway/0.7")
                .timeout(std::time::Duration::from_secs(12))
                .send()
                .await
                .map_err(|e| ChatError::BadGateway(format!("Failed to reach skills.sh: {e}")))?
        };

        if !res.status().is_success() {
            return Err(ChatError::BadGateway(format!("skills.sh returned HTTP {}", res.status().as_u16())));
        }
        let body: Value = res.json().await.map_err(|e| ChatError::BadGateway(format!("Invalid JSON from skills.sh: {e}")))?;

        let mut items = body.get("skills").and_then(Value::as_array).cloned().unwrap_or_default();
        // Ensure every item has a stable `id` (`source/skillId`) for leaderboard results
        for item in &mut items {
            if let Some(obj) = item.as_object_mut() {
                if obj.get("id").and_then(Value::as_str).is_none_or(str::is_empty) {
                    let src = obj.get("source").and_then(Value::as_str).unwrap_or("");
                    let sid = obj.get("skillId").and_then(Value::as_str).unwrap_or("");
                    if !src.is_empty() && !sid.is_empty() {
                        obj.insert("id".into(), Value::String(format!("{src}/{sid}")));
                    }
                }
            }
        }

        let up_total = body.get("total").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(items.len());

        if let Ok(mut guard) = marketplace_query_cache().lock() {
            if guard.len() > 100 {
                guard.retain(|_, (ts, ..)| ts.elapsed() < QUERY_CACHE_TTL);
            }
            guard.insert(cache_key, (Instant::now(), items.clone(), up_total));
        }
        (items, up_total)
    };

    let filtered: Vec<Value> = if official_only {
        all_skills.into_iter().filter(|s| s.get("isOfficial").and_then(Value::as_bool).unwrap_or(false)).collect()
    } else {
        all_skills
    };

    let page_offset = if use_leaderboard { offset % 200 } else { offset };
    let local_total = filtered.len();
    let end = (page_offset + limit).min(local_total);
    let mut skills: Vec<Value> = if page_offset < local_total { filtered[page_offset..end].to_vec() } else { Vec::new() };
    let total = if official_only { local_total } else { upstream_total.max(local_total) };
    let has_more = if use_leaderboard && !official_only { (offset + skills.len()) < total } else { end < local_total };

    // Concurrently enrich unique GitHub repositories in this page with cached star/fork/description stats
    let mut seen_repos = HashSet::new();
    let unique_repos: Vec<String> = skills
        .iter()
        .filter_map(|s| s.get("source").and_then(Value::as_str))
        .filter(|src| is_safe_repo(src) && !src.contains('.'))
        .filter(|src| seen_repos.insert((*src).to_string()))
        .take(20)
        .map(String::from)
        .collect();

    let mut join_set = tokio::task::JoinSet::new();
    for repo in unique_repos {
        let eng = engine.clone();
        join_set.spawn(async move { fetch_repo_stats(eng, repo).await });
    }
    let mut stats_map: HashMap<String, RepoStats> = HashMap::new();
    while let Some(res) = join_set.join_next().await {
        if let Ok((repo, Some(stats))) = res {
            stats_map.insert(repo, stats);
        }
    }

    for item in &mut skills {
        if let Some(obj) = item.as_object_mut() {
            if let Some(src) = obj.get("source").and_then(Value::as_str).map(String::from) {
                if let Some(stats) = stats_map.get(&src) {
                    if let Ok(val) = serde_json::to_value(stats) {
                        obj.insert("repo_stats".into(), val);
                    }
                }
            }
        }
    }

    Ok(json!({
        "view": view,
        "query": raw_q,
        "official": official_only,
        "skills": skills,
        "total": total,
        "offset": offset,
        "has_more": has_more,
    }))
}

/// Larger files are not skills, and every byte ends up in prompts.
const MAX_SKILL_BYTES: usize = 512 * 1024;

/// Downloads one skill. `skill_id` is its folder or its frontmatter name; a file that matches
/// neither is only accepted when it is the repository's single skill.
pub async fn fetch(engine: &GatewayEngine, source: &str, skill_id: &str) -> Result<RemoteSkill, ChatError> {
    let (source, skill_id) = (source.trim(), skill_id.trim());
    if !is_safe_repo(source) {
        return Err(ChatError::BadRequest("Invalid GitHub repository source (expected owner/repo)".into()));
    }
    if !is_safe_skill_id(skill_id) {
        return Err(ChatError::BadRequest("Invalid skillId".into()));
    }
    for path in [format!("skills/{skill_id}/SKILL.md"), format!("{skill_id}/SKILL.md"), format!(".claude/skills/{skill_id}/SKILL.md")] {
        if let Some(skill) = download(engine, source, &path, skill_id).await {
            return Ok(skill);
        }
    }
    let wanted = normalize_name(skill_id);
    // Listings often prefix the folder with the owner (`vercel-react-…` lives in `react-…`).
    let mut guesses = vec!["SKILL.md".to_string()];
    if let Some((_, short)) = skill_id.split_once('-').filter(|(_, rest)| !rest.is_empty()) {
        guesses.insert(0, format!("skills/{short}/SKILL.md"));
        guesses.insert(1, format!("{short}/SKILL.md"));
    }
    for path in guesses {
        if let Some(skill) = download(engine, source, &path, skill_id).await.filter(|s| s.name == wanted) {
            return Ok(skill);
        }
    }
    let paths = skill_paths(engine, source).await;
    let single = paths.len() == 1;
    for path in rank_paths(paths, skill_id).into_iter().take(8) {
        if let Some(skill) = download(engine, source, &path, skill_id).await {
            if single || folder_is(&path, skill_id) || skill.name == wanted {
                return Ok(skill);
            }
        }
    }
    Err(ChatError::NotFound(format!("Could not locate SKILL.md for '{skill_id}' in github.com/{source}")))
}

async fn download(engine: &GatewayEngine, source: &str, path: &str, skill_id: &str) -> Option<RemoteSkill> {
    let source_url = format!("https://raw.githubusercontent.com/{source}/HEAD/{path}");
    let req = engine.http_client.get(&source_url).header("User-Agent", "eay-gateway").timeout(Duration::from_secs(8));
    let resp = req.send().await.ok().filter(|r| r.status().is_success())?;
    if resp.content_length().is_some_and(|n| n > MAX_SKILL_BYTES as u64) {
        return None;
    }
    let raw = resp.text().await.ok().filter(|t| !t.trim().is_empty() && t.len() <= MAX_SKILL_BYTES)?;
    let (name, description, prompt) = parse_frontmatter(&raw);
    Some(RemoteSkill {
        name: normalize_name(name.as_deref().unwrap_or(skill_id)),
        description: description.unwrap_or_else(|| format!("Imported from {source}")),
        prompt,
        raw,
        source: source.to_string(),
        github_url: format!("https://github.com/{source}/blob/HEAD/{path}"),
        source_url,
        path: path.to_string(),
    })
}

/// Every `SKILL.md` in the repository, or none when GitHub's API is unavailable or rate limited.
async fn skill_paths(engine: &GatewayEngine, source: &str) -> Vec<String> {
    let url = format!("https://api.github.com/repos/{source}/git/trees/HEAD?recursive=1");
    let req = engine.http_client.get(&url).header("User-Agent", "eay-gateway").timeout(Duration::from_secs(10));
    let tree = match req.send().await {
        Ok(r) if r.status().is_success() => r.json::<Value>().await.unwrap_or_default(),
        _ => return Vec::new(),
    };
    let paths = tree["tree"].as_array().into_iter().flatten().filter_map(|item| item["path"].as_str());
    paths.filter(|p| p.rsplit('/').next().is_some_and(|f| f.eq_ignore_ascii_case("skill.md"))).map(String::from).collect()
}

fn folder_is(path: &str, skill_id: &str) -> bool {
    path.rsplit('/').nth(1).is_some_and(|folder| folder.eq_ignore_ascii_case(skill_id))
}

/// Most likely file first: the exact folder, then paths that mention the id, then the rest.
fn rank_paths(mut paths: Vec<String>, skill_id: &str) -> Vec<String> {
    let needle = skill_id.to_lowercase();
    paths.sort_by_key(|p| if folder_is(p, skill_id) { 0 } else { 2 - u8::from(p.to_lowercase().contains(&needle)) });
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exact_folder_ranks_before_a_path_that_only_contains_the_id() {
        let paths = ["other/SKILL.md", "skills/latest/SKILL.md", "plugins/x/Test/SKILL.md"].map(String::from).to_vec();
        assert_eq!(rank_paths(paths, "test"), ["plugins/x/Test/SKILL.md", "skills/latest/SKILL.md", "other/SKILL.md"]);
        assert!(!folder_is("SKILL.md", "test") && !folder_is("skills/latest/SKILL.md", "test"));
    }
}
