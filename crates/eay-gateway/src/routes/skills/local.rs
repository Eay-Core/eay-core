use super::*;
use crate::error::GatewayError;
use axum::{
    extract::{Query, State},
    Json,
};
use eay_gateway_core::engine::GatewayEngine;
use eay_gateway_core::skills::{find_installed, parse_frontmatter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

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
pub(super) struct LocalDiscoveredSkill {
    pub(super) name: String,
    pub(super) description: String,
    #[serde(skip_serializing)]
    pub(super) prompt: String,
    pub(super) sources: Vec<String>,
    /// Upstream repository (e.g. `vercel-labs/skills`) resolved from `~/.agents/.skill-lock.json` if present.
    pub(super) repo_source: Option<String>,
    pub(super) path: String,
    /// `"new"` | `"updated"` | `"installed"`
    pub(super) status: &'static str,
}

/// Reads `~/.agents/.skill-lock.json` (written by `npx skills`) to map normalized skill names
/// to their upstream GitHub repository (`owner/repo`) for automatic grouping.
pub(super) fn load_agents_skill_lock() -> HashMap<String, String> {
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
                let norm_k = normalize_name(k);
                if !norm_k.is_empty() {
                    map.insert(norm_k, src.to_string());
                }
            }
        }
    }
    map
}

#[derive(Debug, Serialize)]
pub(super) struct LocalScannedDir {
    pub(super) label: String,
    pub(super) path: String,
    pub(super) exists: bool,
}

pub(super) fn default_local_skill_roots() -> Vec<(String, std::path::PathBuf)> {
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

/// Installed skills by lowercase name: (prompt, description).
fn installed_skills(engine: &GatewayEngine) -> HashMap<String, (String, String)> {
    engine.store.list_skills().into_iter().map(|s| (s.name.to_lowercase(), (s.prompt, s.description))).collect()
}

pub(super) fn scan_local_skill_roots(
    roots: &[(String, std::path::PathBuf)],
    existing: &HashMap<String, (String, String)>,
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
            let (fm_name, fm_desc, body) = parse_frontmatter(&raw);
            let name = normalize_name(fm_name.as_deref().unwrap_or(&fallback_name));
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
            if !seen_canon_files.insert(canon) {
                continue;
            }

            let status = match existing.get(&name) {
                None => "new",
                Some((prompt, desc)) if prompt.trim() == body.trim() && fm_desc.as_ref().is_none_or(|d| d == desc) => "installed",
                Some(_) => "updated",
            };
            let repo_source = lock_map.get(&name).or_else(|| lock_map.get(&normalize_name(&fallback_name))).cloned();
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

pub(super) fn build_scan_roots(custom_dir: Option<&str>) -> Vec<(String, std::path::PathBuf)> {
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
    let existing_map = installed_skills(&engine);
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
    let existing_map = installed_skills(&engine);
    let roots = build_scan_roots(payload.dir.as_deref());

    let (_, discovered) = tokio::task::spawn_blocking(move || {
        let lock_map = load_agents_skill_lock();
        scan_local_skill_roots(&roots, &existing_map, &lock_map)
    })
    .await
    .map_err(|e| GatewayError::Internal(e.to_string()))?;

    let selected: Option<HashSet<String>> =
        payload.names.map(|list| list.into_iter().map(|n| normalize_name(&n)).filter(|n| !n.is_empty()).collect());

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
                // A known repository is kept, so the skill can be updated from it later.
                let local = || format!("local:{}", item.sources.first().map(String::as_str).unwrap_or("device"));
                let source = item.repo_source.clone().unwrap_or_else(local);
                // Updating keeps the installed skill's own name (its case may differ) and whether it is on.
                let old = find_installed(&engine, &item.name);
                let (name, enabled) = old.as_ref().map_or((item.name.as_str(), true), |o| (o.name.as_str(), o.enabled));
                if engine.store.save_skill(name, &item.description, &item.prompt, enabled, Some(&source)).is_ok() {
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
