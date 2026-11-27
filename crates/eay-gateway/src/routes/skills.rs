use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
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
type MarketplaceQueryCache = Mutex<HashMap<String, (Instant, Vec<Value>)>>;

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

#[derive(Deserialize)]
pub struct SaveSkillPayload {
    name: Option<String>,
    #[serde(default)]
    description: String,
    prompt: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    source: Option<String>,
}

#[derive(Deserialize)]
pub struct MarketplaceSearchQuery {
    q: Option<String>,
    view: Option<String>,
    official: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Deserialize)]
pub struct MarketplaceFetchPayload {
    source: String,
    #[serde(alias = "skillId")]
    skill_id: String,
}

fn default_true() -> bool {
    true
}

fn is_safe_repo(source: &str) -> bool {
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

/// Extracts optional YAML frontmatter (`--- ... ---`) into (name, description, body).
fn parse_skill_frontmatter(raw: &str) -> (Option<String>, Option<String>, String) {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed.strip_prefix("---\n").or_else(|| trimmed.strip_prefix("---\r\n")) else {
        return (None, None, trimmed.trim().to_string());
    };
    let Some(end_idx) = rest.find("\n---") else {
        return (None, None, trimmed.trim().to_string());
    };
    let fm = &rest[..end_idx];
    let after = &rest[end_idx + 4..];
    let body = after.trim_start_matches('\r').trim_start_matches('\n').trim().to_string();

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    for line in fm.lines() {
        let l = line.trim();
        if let Some(val) = l.strip_prefix("name:") {
            let clean = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !clean.is_empty() {
                name = Some(clean.to_string());
            }
        } else if let Some(val) = l.strip_prefix("description:") {
            let clean = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !clean.is_empty() {
                description = Some(clean.to_string());
            }
        }
    }
    (name, description, if body.is_empty() { trimmed.trim().to_string() } else { body })
}

pub async fn handle_marketplace_search(
    State(engine): State<GatewayEngine>,
    Query(query): Query<MarketplaceSearchQuery>,
) -> Result<Json<Value>, GatewayError> {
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
        .and_then(|g| g.get(&cache_key).filter(|(ts, _)| ts.elapsed() < QUERY_CACHE_TTL).map(|(_, items)| items.clone()));

    let (all_skills, upstream_total) = if let Some(items) = cached_all {
        let len = items.len();
        (items, len)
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
                .map_err(|e| GatewayError::BadGateway(format!("Failed to reach skills.sh: {e}")))?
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
                .map_err(|e| GatewayError::BadGateway(format!("Failed to reach skills.sh: {e}")))?
        };

        if !res.status().is_success() {
            return Err(GatewayError::BadGateway(format!("skills.sh returned HTTP {}", res.status().as_u16())));
        }
        let body: Value = res.json().await.map_err(|e| GatewayError::BadGateway(format!("Invalid JSON from skills.sh: {e}")))?;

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
                guard.retain(|_, (ts, _)| ts.elapsed() < QUERY_CACHE_TTL);
            }
            guard.insert(cache_key, (Instant::now(), items.clone()));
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

    Ok(Json(json!({
        "view": view,
        "query": raw_q,
        "official": official_only,
        "skills": skills,
        "total": total,
        "offset": offset,
        "has_more": has_more,
    })))
}

pub async fn handle_marketplace_fetch(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<MarketplaceFetchPayload>,
) -> Result<Json<Value>, GatewayError> {
    let source = payload.source.trim();
    let skill_id = payload.skill_id.trim();
    if !is_safe_repo(source) {
        return Err(GatewayError::BadRequest("Invalid GitHub repository source (expected owner/repo)".into()));
    }
    if !is_safe_skill_id(skill_id) {
        return Err(GatewayError::BadRequest("Invalid skillId".into()));
    }

    let stripped = skill_id.split_once('-').map(|(_, rest)| rest).filter(|r| !r.is_empty());
    let mut candidates =
        vec![format!("skills/{skill_id}/SKILL.md"), format!("{skill_id}/SKILL.md"), format!(".claude/skills/{skill_id}/SKILL.md")];
    if let Some(short) = stripped {
        candidates.push(format!("skills/{short}/SKILL.md"));
        candidates.push(format!("{short}/SKILL.md"));
    }
    candidates.push("SKILL.md".into());

    let mut found: Option<(String, String, String)> = None;

    'direct: for branch in ["main", "master"] {
        for path in &candidates {
            let url = format!("https://raw.githubusercontent.com/{source}/{branch}/{path}");
            if let Ok(resp) =
                engine.http_client.get(&url).header("User-Agent", "eay-gateway/0.6").timeout(std::time::Duration::from_secs(8)).send().await
            {
                if resp.status().is_success() {
                    if let Ok(text) = resp.text().await {
                        if !text.trim().is_empty() {
                            found = Some((text, url, path.clone()));
                            break 'direct;
                        }
                    }
                }
            }
        }
    }

    // Fallback: query GitHub tree API to locate SKILL.md inside nested directories
    if found.is_none() {
        let tree_url = format!("https://api.github.com/repos/{source}/git/trees/HEAD?recursive=1");
        if let Ok(resp) = engine
            .http_client
            .get(&tree_url)
            .header("User-Agent", "eay-gateway/0.6")
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(tree_json) = resp.json::<Value>().await {
                    let skill_paths: Vec<String> = tree_json["tree"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|item| item["path"].as_str())
                        .filter(|p| p.ends_with("SKILL.md") || p.ends_with("skill.md"))
                        .map(String::from)
                        .collect();

                    let needle_lower = skill_id.to_lowercase();
                    let short_lower = stripped.map(|s| s.to_lowercase());
                    let best_path = skill_paths
                        .iter()
                        .find(|p| p.to_lowercase().contains(&needle_lower))
                        .or_else(|| short_lower.as_ref().and_then(|s| skill_paths.iter().find(|p| p.to_lowercase().contains(s))))
                        .or_else(|| skill_paths.first());

                    if let Some(path) = best_path {
                        let raw_url = format!("https://raw.githubusercontent.com/{source}/HEAD/{path}");
                        if let Ok(raw_resp) = engine
                            .http_client
                            .get(&raw_url)
                            .header("User-Agent", "eay-gateway/0.6")
                            .timeout(std::time::Duration::from_secs(10))
                            .send()
                            .await
                        {
                            if raw_resp.status().is_success() {
                                if let Ok(text) = raw_resp.text().await {
                                    if !text.trim().is_empty() {
                                        found = Some((text, raw_url, path.clone()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let Some((raw, source_url, path)) = found else {
        return Err(GatewayError::NotFound(format!("Could not locate SKILL.md for '{skill_id}' in github.com/{source}")));
    };

    let (fm_name, fm_desc, body) = parse_skill_frontmatter(&raw);
    let clean_name = fm_name
        .unwrap_or_else(|| skill_id.to_string())
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect::<String>();

    Ok(Json(json!({
        "name": clean_name,
        "description": fm_desc.unwrap_or_else(|| format!("Imported from {source}")),
        "prompt": body,
        "raw": raw,
        "source": source,
        "source_url": source_url,
        "github_url": format!("https://github.com/{source}/blob/HEAD/{path}"),
        "path": path,
    })))
}

pub async fn handle_list_skills(State(engine): State<GatewayEngine>) -> Json<Value> {
    let mut skills = engine.store.list_skills();
    // Auto-enrich any `local:*` skills whose upstream GitHub repo is known in ~/.agents/.skill-lock.json
    if skills.iter().any(|s| s.source.as_deref().is_some_and(|src| src.starts_with("local:"))) {
        let lock_map = load_agents_skill_lock();
        if !lock_map.is_empty() {
            let mut upgraded = false;
            for sk in &skills {
                if sk.source.as_deref().is_some_and(|src| src.starts_with("local:")) {
                    let norm = normalize_skill_name(&sk.name);
                    if let Some(repo) = lock_map.get(&norm) {
                        if engine.store.save_skill(&sk.name, &sk.description, &sk.prompt, sk.enabled, Some(repo)).is_ok() {
                            upgraded = true;
                        }
                    }
                }
            }
            if upgraded {
                skills = engine.store.list_skills();
            }
        }
    }
    Json(json!({ "skills": skills }))
}

pub async fn handle_save_skill(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<SaveSkillPayload>,
) -> Result<Json<Value>, GatewayError> {
    let name = payload.name.as_deref().unwrap_or("");
    let skill = engine
        .store
        .save_skill(name, &payload.description, &payload.prompt, payload.enabled, payload.source.as_deref())
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "skill": skill })))
}

pub async fn handle_put_skill(
    State(engine): State<GatewayEngine>,
    Path(name): Path<String>,
    Json(payload): Json<SaveSkillPayload>,
) -> Result<Json<Value>, GatewayError> {
    let skill = engine
        .store
        .save_skill(&name, &payload.description, &payload.prompt, payload.enabled, payload.source.as_deref())
        .map_err(GatewayError::BadRequest)?;
    Ok(Json(json!({ "skill": skill })))
}

pub async fn handle_toggle_skill(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Result<Json<Value>, GatewayError> {
    let skill = engine.store.toggle_skill(&name).map_err(GatewayError::NotFound)?;
    Ok(Json(json!({ "skill": skill })))
}

pub async fn handle_delete_skill(State(engine): State<GatewayEngine>, Path(name): Path<String>) -> Json<Value> {
    let deleted = engine.store.delete_skill(&name).unwrap_or(false);
    Json(json!({ "status": if deleted { "deleted" } else { "not_found" } }))
}

// ---- Local Device Skill Discovery & Deduplicated Import --------------------

#[derive(Deserialize)]
pub struct LocalSkillScanQuery {
    dir: Option<String>,
}

#[derive(Deserialize)]
pub struct LocalSkillImportPayload {
    #[serde(default)]
    names: Option<Vec<String>>,
    #[serde(default)]
    overwrite: bool,
    dir: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct LocalDiscoveredSkill {
    name: String,
    description: String,
    #[serde(skip_serializing)]
    prompt: String,
    sources: Vec<String>,
    /// Upstream repository (e.g. `vercel-labs/skills`) resolved from `~/.agents/.skill-lock.json` if present.
    repo_source: Option<String>,
    path: String,
    /// `"new"` | `"updated"` | `"installed"`
    status: &'static str,
}

/// Reads `~/.agents/.skill-lock.json` (written by `npx skills`) to map normalized skill names
/// to their upstream GitHub repository (`owner/repo`) for automatic grouping.
fn load_agents_skill_lock() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from) else {
        return map;
    };
    let lock_path = home.join(".agents").join(".skill-lock.json");
    let Ok(text) = std::fs::read_to_string(&lock_path) else {
        return map;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return map;
    };
    if let Some(obj) = val.get("skills").and_then(Value::as_object) {
        for (k, entry) in obj {
            if let Some(src) = entry.get("source").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                let norm_k = normalize_skill_name(k);
                if !norm_k.is_empty() {
                    map.insert(norm_k, src.to_string());
                }
            }
        }
    }
    map
}

#[derive(Debug, Serialize)]
struct LocalScannedDir {
    label: String,
    path: String,
    exists: bool,
}

fn normalize_skill_name(raw: &str) -> String {
    let cleaned: String =
        raw.trim().to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    cleaned.trim_matches('-').to_string()
}

fn default_local_skill_roots() -> Vec<(String, std::path::PathBuf)> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from);
    let Some(home) = home else {
        return Vec::new();
    };
    vec![
        ("agents".to_string(), home.join(".agents").join("skills")),
        ("claude".to_string(), home.join(".claude").join("skills")),
        ("cursor".to_string(), home.join(".cursor").join("skills")),
        ("codex".to_string(), home.join(".codex").join("skills")),
        ("antigravity".to_string(), home.join(".gemini").join("antigravity").join("skills")),
        ("opencode".to_string(), home.join(".config").join("opencode").join("skills")),
        ("windsurf".to_string(), home.join(".windsurf").join("skills")),
    ]
}

fn scan_local_skill_roots(
    roots: &[(String, std::path::PathBuf)],
    existing_prompts: &HashMap<String, String>,
    lock_map: &HashMap<String, String>,
) -> (Vec<LocalScannedDir>, Vec<LocalDiscoveredSkill>) {
    let mut scanned_dirs = Vec::new();
    let mut seen_canon_files: HashSet<std::path::PathBuf> = HashSet::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    let mut skills: Vec<LocalDiscoveredSkill> = Vec::new();

    for (label, dir) in roots {
        let exists = dir.is_dir();
        scanned_dirs.push(LocalScannedDir { label: label.clone(), path: dir.to_string_lossy().into_owned(), exists });
        if !exists {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut entry_paths: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
        entry_paths.sort();

        for entry_path in entry_paths {
            let (skill_file, fallback_name) = if entry_path.is_dir() {
                let upper = entry_path.join("SKILL.md");
                let lower = entry_path.join("skill.md");
                let file = if upper.is_file() {
                    upper
                } else if lower.is_file() {
                    lower
                } else {
                    continue;
                };
                let folder_name = entry_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (file, folder_name)
            } else if entry_path.is_file() && entry_path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("md"))
            {
                let stem = entry_path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (entry_path, stem)
            } else {
                continue;
            };

            let canon = std::fs::canonicalize(&skill_file).unwrap_or_else(|_| skill_file.clone());
            // Read and parse before deduping so symlinked directories still record their source label
            let Ok(raw) = std::fs::read_to_string(&canon) else {
                continue;
            };
            if raw.trim().is_empty() {
                continue;
            }
            let (fm_name, fm_desc, body) = parse_skill_frontmatter(&raw);
            let name = normalize_skill_name(fm_name.as_deref().unwrap_or(&fallback_name));
            if name.is_empty() {
                continue;
            }

            // Dedup by normalized name (and symlink canonical path): merge source labels, never duplicate
            if let Some(&idx) = index_by_name.get(&name) {
                if !skills[idx].sources.contains(label) {
                    skills[idx].sources.push(label.clone());
                }
                seen_canon_files.insert(canon);
                continue;
            }
            if !seen_canon_files.insert(canon.clone()) {
                continue;
            }

            let status = match existing_prompts.get(&name) {
                None => "new",
                Some(existing_body) if existing_body.trim() == body.trim() => "installed",
                Some(_) => "updated",
            };
            let repo_source = lock_map.get(&name).or_else(|| lock_map.get(&normalize_skill_name(&fallback_name))).cloned();
            let description = fm_desc.unwrap_or_else(|| {
                if let Some(ref repo) = repo_source {
                    format!("Imported from {repo}")
                } else {
                    format!("Imported from local {label} skills")
                }
            });

            index_by_name.insert(name.clone(), skills.len());
            skills.push(LocalDiscoveredSkill {
                name,
                description,
                prompt: body,
                sources: vec![label.clone()],
                repo_source,
                path: skill_file.to_string_lossy().into_owned(),
                status,
            });
        }
    }

    skills.sort_by(|a, b| {
        let rank = |s: &str| match s {
            "new" => 0,
            "updated" => 1,
            _ => 2,
        };
        rank(a.status).cmp(&rank(b.status)).then_with(|| a.name.cmp(&b.name))
    });

    (scanned_dirs, skills)
}

fn build_scan_roots(custom_dir: Option<&str>) -> Vec<(String, std::path::PathBuf)> {
    let mut roots = default_local_skill_roots();
    if let Some(raw) = custom_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let expanded = if let Some(rest) = raw.strip_prefix("~/") {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(rest)).unwrap_or_else(|| std::path::PathBuf::from(raw))
        } else {
            std::path::PathBuf::from(raw)
        };
        roots.insert(0, ("custom".to_string(), expanded));
    }
    roots
}

/// `GET /gateway/skills/local/scan?dir=` discovers locally installed skills across standard
/// developer directories (`~/.agents/skills`, `~/.claude/skills`, `~/.cursor/skills`, etc.),
/// deduplicating symlinks and identical names and comparing against already-installed skills.
pub async fn handle_local_skills_scan(
    State(engine): State<GatewayEngine>,
    Query(q): Query<LocalSkillScanQuery>,
) -> Result<Json<Value>, GatewayError> {
    let existing_map: HashMap<String, String> = engine.store.list_skills().into_iter().map(|s| (s.name.to_lowercase(), s.prompt)).collect();
    let roots = build_scan_roots(q.dir.as_deref());

    let (scanned_dirs, skills) = tokio::task::spawn_blocking(move || {
        let lock_map = load_agents_skill_lock();
        scan_local_skill_roots(&roots, &existing_map, &lock_map)
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?;

    let new_count = skills.iter().filter(|s| s.status == "new").count();
    let updated_count = skills.iter().filter(|s| s.status == "updated").count();
    let installed_count = skills.iter().filter(|s| s.status == "installed").count();

    Ok(Json(json!({
        "scanned_dirs": scanned_dirs,
        "skills": skills,
        "summary": {
            "total": skills.len(),
            "new": new_count,
            "updated": updated_count,
            "installed": installed_count,
        }
    })))
}

/// `POST /gateway/skills/local/import` imports selected (or all new) local skills into the
/// gateway store without creating duplicates. Existing skills are skipped unless `overwrite: true`.
pub async fn handle_local_skills_import(
    State(engine): State<GatewayEngine>,
    Json(payload): Json<LocalSkillImportPayload>,
) -> Result<Json<Value>, GatewayError> {
    let existing_map: HashMap<String, String> = engine.store.list_skills().into_iter().map(|s| (s.name.to_lowercase(), s.prompt)).collect();
    let roots = build_scan_roots(payload.dir.as_deref());

    let (_, discovered) = tokio::task::spawn_blocking(move || {
        let lock_map = load_agents_skill_lock();
        scan_local_skill_roots(&roots, &existing_map, &lock_map)
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?;

    let selected: Option<HashSet<String>> =
        payload.names.map(|list| list.into_iter().map(|n| normalize_skill_name(&n)).filter(|n| !n.is_empty()).collect());

    let mut imported = Vec::new();
    let mut updated = Vec::new();
    let mut skipped = Vec::new();

    for item in discovered {
        if let Some(ref sel) = selected {
            if !sel.contains(&item.name) {
                continue;
            }
        }
        match item.status {
            "installed" => {
                skipped.push(item.name);
            }
            "updated" if !payload.overwrite => {
                skipped.push(item.name);
            }
            status => {
                let source = format!("local:{}", item.sources.first().map(String::as_str).unwrap_or("device"));
                if engine.store.save_skill(&item.name, &item.description, &item.prompt, true, Some(&source)).is_ok() {
                    if status == "updated" {
                        updated.push(item.name);
                    } else {
                        imported.push(item.name);
                    }
                } else {
                    skipped.push(item.name);
                }
            }
        }
    }

    Ok(Json(json!({
        "imported": imported,
        "updated": updated,
        "skipped": skipped,
        "total_imported": imported.len() + updated.len(),
    })))
}

#[cfg(test)]
mod local_scan_tests {
    use super::*;

    #[test]
    fn deduplicates_across_roots_and_marks_installed_and_updated() {
        let tmp = std::env::temp_dir().join(format!("eay-local-skills-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dir_a = tmp.join("agents");
        let dir_b = tmp.join("claude");
        std::fs::create_dir_all(dir_a.join("rust-testing")).expect("dir_a rust-testing");
        std::fs::create_dir_all(dir_b.join("rust-testing")).expect("dir_b rust-testing");
        std::fs::create_dir_all(dir_b.join("new-skill")).expect("dir_b new-skill");

        std::fs::write(
            dir_a.join("rust-testing").join("SKILL.md"),
            "---\nname: rust-testing\ndescription: Rust tests\n---\nUse cargo test.",
        )
        .expect("write a");
        // Duplicate name in second directory should merge source label instead of duplicating
        std::fs::write(
            dir_b.join("rust-testing").join("SKILL.md"),
            "---\nname: rust-testing\ndescription: Duplicate\n---\nUse cargo test.",
        )
        .expect("write b dup");
        std::fs::write(dir_b.join("new-skill").join("SKILL.md"), "---\nname: new-skill\ndescription: Brand new\n---\nDo awesome things.")
            .expect("write b new");

        let mut existing = HashMap::new();
        existing.insert("rust-testing".to_string(), "Use cargo test.".to_string());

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

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
