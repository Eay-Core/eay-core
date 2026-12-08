//! Layer 3 — Knowledge: human-approved conventions, decisions, pitfalls and lessons, one Markdown
//! file each under `.eay/cortex/knowledge/`. Agents never write here directly: they file Proposals
//! (`.eay/cortex/proposals/`) that a human approves, edits or rejects.

use super::{cortex_dir, load_map, write_atomic, CortexMap};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const KNOWLEDGE_SUBDIR: &str = "knowledge";
pub const PROPOSALS_SUBDIR: &str = "proposals";
const KINDS: &[&str] = &["convention", "decision", "pitfall", "lesson", "fact"];
const MAX_TITLE: usize = 120;
const MAX_BODY: usize = 8_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KnowledgeEntry {
    pub id: String,
    pub kind: String,
    pub title: String,
    /// Stored as the Markdown body, not in the front matter.
    #[serde(default)]
    pub body: String,
    /// Project files this entry is about. When one changes, the entry is reported `stale`.
    #[serde(default)]
    pub sources: Vec<String>,
    /// Content hash of each source when the entry was written (same order as `sources`).
    #[serde(default)]
    pub source_hashes: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub approved_at: f64,
    /// Session that proposed it, for traceability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session: Option<String>,
    /// Computed on read and returned by the API; stripped before writing the file.
    #[serde(default)]
    pub stale: bool,
}

/// Input for creating or updating an entry (from the UI or an approved proposal).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct KnowledgeInput {
    #[serde(default)]
    pub kind: Option<String>,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Proposal {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub sources: Vec<String>,
    pub proposed_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session: Option<String>,
    /// Existing entry that looks like the same thing (same normalized title), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
}

fn validate(input: &KnowledgeInput) -> Result<(String, String, String), String> {
    let title = input.title.trim();
    let body = input.body.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return Err(format!("Title must be 1-{MAX_TITLE} characters"));
    }
    if body.is_empty() || body.len() > MAX_BODY {
        return Err(format!("Body must be 1-{MAX_BODY} bytes"));
    }
    let kind = input.kind.as_deref().map(str::trim).filter(|k| !k.is_empty()).unwrap_or("fact").to_ascii_lowercase();
    if !KINDS.contains(&kind.as_str()) {
        return Err(format!("Kind must be one of: {}", KINDS.join(", ")));
    }
    Ok((kind, title.to_string(), body.to_string()))
}

/// Ids become file names, so only a safe slug is accepted from callers.
fn checked_id(id: &str) -> Result<&str, String> {
    let ok = !id.is_empty() && id.len() <= 80 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(id)
    } else {
        Err("Invalid id".into())
    }
}

fn slug(title: &str) -> String {
    let s: String = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let s: String = s.chars().take(48).collect();
    if s.is_empty() {
        "entry".into()
    } else {
        s
    }
}

fn normalized_title(t: &str) -> String {
    t.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn source_hashes(map: Option<&CortexMap>, sources: &[String]) -> Vec<String> {
    sources.iter().map(|s| map.and_then(|m| m.files.get(s)).map(|f| f.hash.clone()).unwrap_or_default()).collect()
}

/// Front matter (JSON on one line, so no YAML dependency) + Markdown body.
fn render(entry: &KnowledgeEntry) -> String {
    let mut meta = serde_json::to_value(entry).unwrap_or_default();
    if let Some(o) = meta.as_object_mut() {
        o.remove("body");
        o.remove("stale");
    }
    format!("---\n{meta}\n---\n# {}\n\n{}\n", entry.title, entry.body)
}

fn parse(text: &str) -> Option<KnowledgeEntry> {
    let rest = text.strip_prefix("---\n")?;
    let (meta, body) = rest.split_once("\n---\n")?;
    let mut entry: KnowledgeEntry = serde_json::from_str(meta.trim()).ok()?;
    let body = body.trim_start();
    // Drop the `# Title` line the renderer adds; keep anything a human wrote below it.
    entry.body = match body.strip_prefix("# ") {
        Some(b) => b.split_once('\n').map(|(_, r)| r.trim().to_string()).unwrap_or_default(),
        None => body.trim().to_string(),
    };
    Some(entry)
}

fn dir(root: &Path, sub: &str) -> std::path::PathBuf {
    cortex_dir(root).join(sub)
}

fn mark_stale(entry: &mut KnowledgeEntry, map: Option<&CortexMap>) {
    let Some(map) = map else { return };
    entry.stale =
        entry.sources.iter().zip(entry.source_hashes.iter().chain(std::iter::repeat(&String::new()))).any(|(src, saved)| {
            match map.files.get(src) {
                Some(f) => !saved.is_empty() && f.hash != *saved,
                None => true,
            }
        });
}

/// All entries, pinned first, then newest first. `stale` is computed against the saved Map.
pub fn list_knowledge(root: &Path) -> Vec<KnowledgeEntry> {
    let map = load_map(root);
    let Ok(rd) = std::fs::read_dir(dir(root, KNOWLEDGE_SUBDIR)) else { return Vec::new() };
    let mut out: Vec<KnowledgeEntry> = rd
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| parse(&t))
        .collect();
    for e in &mut out {
        mark_stale(e, map.as_ref());
    }
    out.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.approved_at.total_cmp(&a.approved_at)).then(a.id.cmp(&b.id)));
    out
}

pub fn get_knowledge(root: &Path, id: &str) -> Result<Option<KnowledgeEntry>, String> {
    let path = dir(root, KNOWLEDGE_SUBDIR).join(format!("{}.md", checked_id(id)?));
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
    let mut entry = parse(&text);
    if let Some(e) = entry.as_mut() {
        mark_stale(e, load_map(root).as_ref());
    }
    Ok(entry)
}

/// Creates (`id` None) or replaces an entry. Source hashes are re-captured, which clears `stale`.
pub fn save_knowledge(
    root: &Path,
    id: Option<&str>,
    input: &KnowledgeInput,
    origin_session: Option<&str>,
) -> Result<KnowledgeEntry, String> {
    let (kind, title, body) = validate(input)?;
    let id = match id {
        Some(i) => checked_id(i)?.to_string(),
        None => unique_id(&dir(root, KNOWLEDGE_SUBDIR), &slug(&title)),
    };
    let sources: Vec<String> =
        input.sources.iter().map(|s| s.trim().trim_start_matches("./").to_string()).filter(|s| !s.is_empty()).collect();
    let map = load_map(root);
    let previous = get_knowledge(root, &id)?;
    let entry = KnowledgeEntry {
        source_hashes: source_hashes(map.as_ref(), &sources),
        id: id.clone(),
        kind,
        title,
        body,
        sources,
        pinned: input.pinned,
        approved_at: previous.as_ref().map_or_else(crate::store::now, |p| p.approved_at),
        origin_session: origin_session.map(str::to_string).or_else(|| previous.and_then(|p| p.origin_session)),
        stale: false,
    };
    write_atomic(&dir(root, KNOWLEDGE_SUBDIR).join(format!("{id}.md")), render(&entry).as_bytes())?;
    Ok(entry)
}

pub fn delete_knowledge(root: &Path, id: &str) -> Result<bool, String> {
    let path = dir(root, KNOWLEDGE_SUBDIR).join(format!("{}.md", checked_id(id)?));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

fn unique_id(dir: &Path, base: &str) -> String {
    if !dir.join(format!("{base}.md")).exists() && !dir.join(format!("{base}.json")).exists() {
        return base.to_string();
    }
    let free = |c: &String| !dir.join(format!("{c}.md")).exists() && !dir.join(format!("{c}.json")).exists();
    // Practically always found in the first few tries; the uuid suffix is the never-collide fallback.
    (2..10_000u32)
        .map(|n| format!("{base}-{n}"))
        .find(free)
        .unwrap_or_else(|| format!("{base}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]))
}

// ---- Proposals ------------------------------------------------------------------------------

/// Files an agent's suggestion for review. A proposal with the same title as a pending one is
/// merged into it instead of piling up duplicates.
pub fn propose(root: &Path, input: &KnowledgeInput, origin_session: Option<&str>) -> Result<Proposal, String> {
    let (kind, title, body) = validate(input)?;
    let key = normalized_title(&title);
    let pdir = dir(root, PROPOSALS_SUBDIR);
    if let Some(mut existing) = list_proposals(root).into_iter().find(|p| normalized_title(&p.title) == key) {
        if !existing.body.contains(&body) {
            existing.body = format!("{}\n\n{body}", existing.body);
        }
        for s in &input.sources {
            if !existing.sources.contains(s) {
                existing.sources.push(s.clone());
            }
        }
        existing.proposed_at = crate::store::now();
        write_atomic(
            &pdir.join(format!("{}.json", existing.id)),
            serde_json::to_string_pretty(&existing).map_err(|e| e.to_string())?.as_bytes(),
        )?;
        return Ok(existing);
    }
    let duplicate_of = list_knowledge(root).into_iter().find(|k| normalized_title(&k.title) == key).map(|k| k.id);
    let proposal = Proposal {
        id: format!("p-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
        kind,
        title,
        body,
        sources: input.sources.clone(),
        proposed_at: crate::store::now(),
        origin_session: origin_session.map(str::to_string),
        duplicate_of,
    };
    write_atomic(
        &pdir.join(format!("{}.json", proposal.id)),
        serde_json::to_string_pretty(&proposal).map_err(|e| e.to_string())?.as_bytes(),
    )?;
    Ok(proposal)
}

pub fn list_proposals(root: &Path) -> Vec<Proposal> {
    let Ok(rd) = std::fs::read_dir(dir(root, PROPOSALS_SUBDIR)) else { return Vec::new() };
    let mut out: Vec<Proposal> = rd
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect();
    out.sort_by(|a, b| b.proposed_at.total_cmp(&a.proposed_at));
    out
}

fn take_proposal(root: &Path, pid: &str) -> Result<(Proposal, std::path::PathBuf), String> {
    let path = dir(root, PROPOSALS_SUBDIR).join(format!("{}.json", checked_id(pid)?));
    let text = std::fs::read_to_string(&path).map_err(|_| format!("Proposal '{pid}' not found"))?;
    let p: Proposal = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok((p, path))
}

/// Turns a proposal into Knowledge. `edited` replaces its fields when the reviewer changed them;
/// a proposal flagged `duplicate_of` updates that entry instead of creating a second one.
pub fn approve_proposal(root: &Path, pid: &str, edited: Option<&KnowledgeInput>) -> Result<KnowledgeEntry, String> {
    let (p, path) = take_proposal(root, pid)?;
    let input = edited.cloned().unwrap_or(KnowledgeInput {
        kind: Some(p.kind.clone()),
        title: p.title.clone(),
        body: p.body.clone(),
        sources: p.sources.clone(),
        pinned: false,
    });
    let target = p.duplicate_of.as_deref().filter(|id| get_knowledge(root, id).ok().flatten().is_some());
    let entry = save_knowledge(root, target, &input, p.origin_session.as_deref())?;
    let _ = std::fs::remove_file(path);
    Ok(entry)
}

pub fn reject_proposal(root: &Path, pid: &str) -> Result<(), String> {
    let (_, path) = take_proposal(root, pid)?;
    std::fs::remove_file(path).map_err(|e| e.to_string())
}

/// Re-captures current file hashes for an existing Knowledge entry after a human verifies its content
/// is still accurate, clearing its `stale` flag without rewriting `approved_at`.
pub fn verify_knowledge(root: &Path, id: &str) -> Result<KnowledgeEntry, String> {
    let id = checked_id(id)?;
    let _ = super::refresh_map(root);
    let map = load_map(root);
    let mut entry = get_knowledge(root, id)?.ok_or_else(|| format!("Knowledge '{id}' not found"))?;
    entry.source_hashes = source_hashes(map.as_ref(), &entry.sources);
    entry.stale = false;
    write_atomic(&dir(root, KNOWLEDGE_SUBDIR).join(format!("{id}.md")), render(&entry).as_bytes())?;
    Ok(entry)
}

/// Approves all pending proposals in the review inbox (oldest first so updates apply in order).
pub fn approve_all_proposals(root: &Path) -> Result<Vec<KnowledgeEntry>, String> {
    let mut pending = list_proposals(root);
    pending.sort_by(|a, b| a.proposed_at.total_cmp(&b.proposed_at));
    let mut approved = Vec::with_capacity(pending.len());
    for p in pending {
        approved.push(approve_proposal(root, &p.id, None)?);
    }
    Ok(approved)
}

/// Rejects all pending proposals in the review inbox.
pub fn reject_all_proposals(root: &Path) -> Result<usize, String> {
    let pending = list_proposals(root);
    let mut count = 0usize;
    for p in pending {
        if reject_proposal(root, &p.id).is_ok() {
            count += 1;
        }
    }
    Ok(count)
}

// ---- Auto-Scan Architecture Bootstrap ----------------------------------------------------------

/// Builds an LLM prompt digest of the project plus deterministic fallback proposals so 1-click
/// Auto-Scan Architecture always produces high-signal reviewable proposals.
pub fn build_bootstrap_digest(root: &Path) -> Result<(String, Vec<KnowledgeInput>), String> {
    let (map, _) = super::refresh_map(root)?;
    let mut lang_counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut dir_counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for (path, f) in &map.files {
        if let Some(l) = &f.lang {
            *lang_counts.entry(l.clone()).or_insert(0) += 1;
        }
        let d = path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_else(|| ".".into());
        *dir_counts.entry(d).or_insert(0) += 1;
    }

    let mut top_langs: Vec<(String, usize)> = lang_counts.into_iter().collect();
    top_langs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut top_dirs: Vec<(String, usize)> = dir_counts.into_iter().collect();
    top_dirs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let hotspots = super::top_hotspots(&map, 6);

    const CANDIDATE_DOCS: &[&str] = &[
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "CLAUDE.md",
        "AGENTS.md",
        "README.md",
    ];
    let mut doc_snippets = Vec::new();
    let mut found_manifests = Vec::new();
    for rel in CANDIDATE_DOCS {
        let p = root.join(rel);
        if p.is_file() {
            if let Ok(txt) = std::fs::read_to_string(&p) {
                found_manifests.push((*rel).to_string());
                let snippet: String = txt.chars().take(900).collect();
                doc_snippets.push(format!("### {rel}\n{snippet}"));
            }
        }
    }

    let mut fallback = Vec::new();
    if !top_langs.is_empty() {
        let langs_str = top_langs.iter().take(5).map(|(l, n)| format!("{l} ({n} files)")).collect::<Vec<_>>().join(", ");
        let dirs_str = top_dirs.iter().take(5).map(|(d, n)| format!("{d}/ ({n})")).collect::<Vec<_>>().join(", ");
        let sources: Vec<String> = found_manifests
            .iter()
            .filter(|m| map.files.contains_key(m.as_str()))
            .take(3)
            .cloned()
            .collect();
        fallback.push(KnowledgeInput {
            kind: Some("fact".into()),
            title: "Repository stack and directory layout".into(),
            body: format!(
                "Indexed {} files ({} symbols). Primary languages: {}. Largest modules: {}.",
                map.files.len(),
                map.symbol_count(),
                langs_str,
                dirs_str
            ),
            sources,
            pinned: true,
        });
    }
    if !hotspots.is_empty() {
        let list = hotspots.iter().take(5).map(|(p, n)| format!("{p} ({n} importers)")).collect::<Vec<_>>().join(", ");
        let sources: Vec<String> = hotspots.iter().take(4).map(|(p, _)| p.clone()).collect();
        fallback.push(KnowledgeInput {
            kind: Some("decision".into()),
            title: "Core high-fan-in modules".into(),
            body: format!(
                "Central shared modules imported across the codebase: {list}. Check callers via the cortex tool before changing their public signatures."
            ),
            sources,
            pinned: false,
        });
    }
    for rule_file in ["CLAUDE.md", "AGENTS.md"] {
        if let Ok(txt) = std::fs::read_to_string(root.join(rule_file)) {
            let summary: String = txt
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .take(4)
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(320)
                .collect();
            if !summary.is_empty() {
                let sources = if map.files.contains_key(rule_file) { vec![rule_file.to_string()] } else { vec![] };
                fallback.push(KnowledgeInput {
                    kind: Some("convention".into()),
                    title: format!("Project rules from {rule_file}"),
                    body: summary,
                    sources,
                    pinned: true,
                });
                break;
            }
        }
    }

    let prompt = format!(
        "Analyze this repository summary and output ONLY a JSON array of 3 to 5 durable Project Cortex knowledge items \
         for future coding agents. Each object MUST have: \"kind\" (one of \"convention\", \"decision\", \"pitfall\", \"fact\"), \
         \"title\" (concise, <= 80 chars), \"body\" (1-3 concrete sentences with exact paths/commands), and \"sources\" \
         (array of 0-3 relative file paths from the repo).\n\n\
         Files: {} ({} symbols)\nLanguages: {}\nTop directories: {}\nCore imported modules: {}\n\n{}",
        map.files.len(),
        map.symbol_count(),
        top_langs.iter().take(6).map(|(l, n)| format!("{l}:{n}")).collect::<Vec<_>>().join(", "),
        top_dirs.iter().take(8).map(|(d, n)| format!("{d}/ ({n})")).collect::<Vec<_>>().join(", "),
        hotspots.iter().map(|(p, n)| format!("{p} ({n} importers)")).collect::<Vec<_>>().join(", "),
        doc_snippets.join("\n\n")
    );

    Ok((prompt, fallback))
}

/// Parses an LLM JSON response into validated `Proposal` entries filed in `.eay/cortex/proposals/`.
pub fn file_bootstrap_proposals(root: &Path, raw_llm: &str, fallback: &[KnowledgeInput]) -> Result<(Vec<Proposal>, &'static str), String> {
    let map = load_map(root);
    let parsed_inputs = extract_json_array(raw_llm)
        .and_then(|val| serde_json::from_value::<Vec<KnowledgeInput>>(val).ok())
        .unwrap_or_default();

    let (chosen, mode): (Vec<KnowledgeInput>, &'static str) = if parsed_inputs.is_empty() {
        (fallback.to_vec(), "heuristic")
    } else {
        (parsed_inputs, "llm")
    };

    let mut filed = Vec::new();
    for mut item in chosen.into_iter().take(6) {
        if let Some(m) = &map {
            item.sources.retain(|s| m.files.contains_key(s.trim().trim_start_matches("./")));
        }
        if let Ok(p) = propose(root, &item, Some("auto-scan")) {
            filed.push(p);
        }
    }
    if filed.is_empty() && mode == "llm" {
        for item in fallback.iter().take(4) {
            if let Ok(p) = propose(root, item, Some("auto-scan")) {
                filed.push(p);
            }
        }
        return Ok((filed, "heuristic"));
    }
    Ok((filed, mode))
}

fn extract_json_array(raw: &str) -> Option<serde_json::Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if v.is_array() {
            return Some(v);
        }
    }
    let start = trimmed.find('[')?;
    let end = trimmed.rfind(']')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(&trimmed[start..=end]).ok().filter(|v| v.is_array())
}

// ---- Migration --------------------------------------------------------------------------------

/// One-time import of `.eay/memory.md` sections (`##` / `###` headings) and the UI's
/// `metadata.cortex.memories` into Knowledge. Idempotent: entries whose normalized title already
/// exists are skipped. `.eay/memory.md` is left in place.
pub fn migrate_legacy_memory(root: &Path, metadata: &serde_json::Value) -> Result<usize, String> {
    let mut existing: Vec<String> = list_knowledge(root).iter().map(|k| normalized_title(&k.title)).collect();
    let mut imported = 0;
    let mut add = |kind: &str, title: &str, body: &str, pinned: bool| -> Result<(), String> {
        let key = normalized_title(title);
        if title.trim().is_empty() || body.trim().is_empty() || existing.contains(&key) {
            return Ok(());
        }
        let kind = match kind {
            "constraint" => "pitfall",
            k if KINDS.contains(&k) => k,
            _ => "fact",
        };
        let body: String = body.trim().chars().take(MAX_BODY).collect();
        save_knowledge(
            root,
            None,
            &KnowledgeInput {
                kind: Some(kind.into()),
                title: title.trim().chars().take(MAX_TITLE).collect(),
                body,
                sources: vec![],
                pinned,
            },
            None,
        )?;
        existing.push(key);
        imported += 1;
        Ok(())
    };

    if let Some(mems) = metadata.pointer("/cortex/memories").and_then(|v| v.as_array()) {
        for m in mems {
            let s = |k: &str| m.get(k).and_then(|v| v.as_str()).unwrap_or("");
            add(s("kind"), s("title"), s("content"), m.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false))?;
        }
    }

    let mem_path = root.join(crate::workspace::EAY_DIR).join(crate::workspace::MEMORY_FILE);
    if let Ok(text) = std::fs::read_to_string(mem_path) {
        let mut sections: Vec<(String, String)> = Vec::new();
        for line in text.lines() {
            let heading = line.strip_prefix("### ").or_else(|| line.strip_prefix("## "));
            match heading {
                Some(h) => sections.push((h.trim().to_string(), String::new())),
                None if line.starts_with("# ") => {}
                None => {
                    if let Some((_, body)) = sections.last_mut() {
                        body.push_str(line);
                        body.push('\n');
                    }
                }
            }
        }
        for (raw_title, body) in sections {
            let lower = raw_title.to_lowercase();
            let kind =
                ["decision", "convention", "constraint", "pitfall", "lesson"].into_iter().find(|k| lower.contains(*k)).unwrap_or("fact");
            let pinned = lower.contains("[pinned]");
            // Strip `[tags]` and the `(2026-11-29 10:00)` stamp `save_memory` appends.
            let mut title = raw_title;
            while let (Some(a), Some(b)) = (title.find('['), title.find(']')) {
                if b < a {
                    break;
                }
                title.replace_range(a..=b, "");
            }
            if let Some(i) = title.rfind(" (") {
                if title.ends_with(')') && title[i..].chars().any(|c| c.is_ascii_digit()) {
                    title.truncate(i);
                }
            }
            add(kind, title.trim(), &body, pinned)?;
        }
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn input(title: &str, body: &str) -> KnowledgeInput {
        KnowledgeInput { kind: Some("convention".into()), title: title.into(), body: body.into(), sources: vec![], pinned: false }
    }

    #[test]
    fn knowledge_crud_round_trips_through_markdown() {
        let dir = tempfile::tempdir().unwrap();
        let e = save_knowledge(dir.path(), None, &input("Use anyhow in bins", "Libraries use thiserror."), None).unwrap();
        assert_eq!(e.id, "use-anyhow-in-bins");
        let again = save_knowledge(dir.path(), None, &input("Use anyhow in bins", "x"), None).unwrap();
        assert_eq!(again.id, "use-anyhow-in-bins-2", "ids never collide");

        let got = get_knowledge(dir.path(), &e.id).unwrap().unwrap();
        assert_eq!(
            (got.title.as_str(), got.body.as_str(), got.kind.as_str()),
            ("Use anyhow in bins", "Libraries use thiserror.", "convention")
        );
        assert_eq!(list_knowledge(dir.path()).len(), 2);
        assert!(delete_knowledge(dir.path(), &e.id).unwrap());
        assert!(!delete_knowledge(dir.path(), &e.id).unwrap());
        assert!(get_knowledge(dir.path(), "../etc/passwd").is_err(), "path traversal rejected");
        assert!(save_knowledge(dir.path(), None, &KnowledgeInput { kind: Some("bogus".into()), ..input("t", "b") }, None).is_err());
    }

    #[test]
    fn entries_go_stale_when_their_source_changes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("auth.rs"), "fn a() {}").unwrap();
        crate::cortex::refresh_map(dir.path()).unwrap();
        let e = save_knowledge(
            dir.path(),
            None,
            &KnowledgeInput { sources: vec!["auth.rs".into()], ..input("Auth flow", "Tokens refresh lazily.") },
            None,
        )
        .unwrap();
        assert!(!get_knowledge(dir.path(), &e.id).unwrap().unwrap().stale);

        fs::write(dir.path().join("auth.rs"), "fn a() { changed() }").unwrap();
        crate::cortex::refresh_map(dir.path()).unwrap();
        let stale = get_knowledge(dir.path(), &e.id).unwrap().unwrap();
        assert!(stale.stale);
        assert_eq!(serde_json::to_value(&stale).unwrap()["stale"], true, "the API sees it");
        let file = std::fs::read_to_string(dir.path().join(".eay/cortex/knowledge/auth-flow.md")).unwrap();
        assert!(!file.contains("stale"), "never written to disk: {file}");

        // Re-saving re-captures the hash and clears it.
        save_knowledge(
            dir.path(),
            Some(&e.id),
            &KnowledgeInput { sources: vec!["auth.rs".into()], ..input("Auth flow", "Updated.") },
            None,
        )
        .unwrap();
        assert!(!get_knowledge(dir.path(), &e.id).unwrap().unwrap().stale);
    }

    #[test]
    fn proposals_need_approval_and_merge_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let p = propose(dir.path(), &input("Dev ports", "Gateway on 20129."), Some("s1")).unwrap();
        let merged = propose(dir.path(), &input("dev  PORTS", "Vite on 1420."), Some("s2")).unwrap();
        assert_eq!(p.id, merged.id, "same title merges into one pending proposal");
        assert!(merged.body.contains("20129") && merged.body.contains("1420"));
        assert!(list_knowledge(dir.path()).is_empty(), "nothing is knowledge before approval");

        let k = approve_proposal(dir.path(), &p.id, None).unwrap();
        assert_eq!(k.origin_session.as_deref(), Some("s1"));
        assert!(list_proposals(dir.path()).is_empty());

        // A later proposal for the same title is flagged and updates that entry on approval.
        let dup = propose(dir.path(), &input("Dev Ports", "Docs on 3000."), None).unwrap();
        assert_eq!(dup.duplicate_of.as_deref(), Some(k.id.as_str()));
        let updated = approve_proposal(dir.path(), &dup.id, None).unwrap();
        assert_eq!(updated.id, k.id);
        assert_eq!(list_knowledge(dir.path()).len(), 1);

        let r = propose(dir.path(), &input("Wrong idea", "nope"), None).unwrap();
        reject_proposal(dir.path(), &r.id).unwrap();
        assert!(list_proposals(dir.path()).is_empty());
        assert_eq!(list_knowledge(dir.path()).len(), 1);
    }

    #[test]
    fn migration_imports_memory_md_and_metadata_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".eay")).unwrap();
        let md = "# Project Memory\n\nintro\n\n### Dev Server Ports (2026-11-29 10:00)\nGateway 20129.\n\n## [decision] [pinned] SQLite first\nNo extra services.\n";
        fs::write(dir.path().join(".eay/memory.md"), md).unwrap();
        let meta = serde_json::json!({ "cortex": { "memories": [
            { "id": "m1", "kind": "constraint", "title": "Never log tokens", "content": "Redact secrets.", "pinned": true },
            { "id": "m2", "kind": "fact", "title": "SQLite First", "content": "dup of memory.md" }
        ] } });
        assert_eq!(migrate_legacy_memory(dir.path(), &meta).unwrap(), 3);
        assert_eq!(migrate_legacy_memory(dir.path(), &meta).unwrap(), 0, "idempotent");

        let all = list_knowledge(dir.path());
        let find = |t: &str| all.iter().find(|k| k.title.eq_ignore_ascii_case(t)).unwrap();
        assert_eq!(find("Dev Server Ports").body, "Gateway 20129.");
        assert_eq!((find("Never log tokens").kind.as_str(), find("Never log tokens").pinned), ("pitfall", true));
        // metadata is imported first, so its "SQLite First" wins over the memory.md duplicate.
        assert_eq!(find("SQLite first").body, "dup of memory.md");
        assert!(dir.path().join(".eay/memory.md").is_file(), "memory.md is kept");
    }

    #[test]
    fn verify_clears_stale_and_batch_proposals_work() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), "pub fn v1() {}\n").unwrap();
        crate::cortex::refresh_map(dir.path()).unwrap();

        let saved = save_knowledge(
            dir.path(),
            None,
            &KnowledgeInput {
                kind: Some("fact".into()),
                title: "Lib entry".into(),
                body: "Main library.".into(),
                sources: vec!["lib.rs".into()],
                pinned: false,
            },
            None,
        )
        .unwrap();
        assert!(!saved.stale);

        fs::write(dir.path().join("lib.rs"), "pub fn v2() {}\n").unwrap();
        crate::cortex::refresh_map(dir.path()).unwrap();
        assert!(get_knowledge(dir.path(), &saved.id).unwrap().unwrap().stale);

        let verified = verify_knowledge(dir.path(), &saved.id).unwrap();
        assert!(!verified.stale);
        assert!(!get_knowledge(dir.path(), &saved.id).unwrap().unwrap().stale);

        propose(dir.path(), &input("Rule A", "Use A."), None).unwrap();
        propose(dir.path(), &input("Rule B", "Use B."), None).unwrap();
        let batch = approve_all_proposals(dir.path()).unwrap();
        assert_eq!(batch.len(), 2);
        assert!(list_proposals(dir.path()).is_empty());

        let (_, fallback) = build_bootstrap_digest(dir.path()).unwrap();
        let (filed, mode) = file_bootstrap_proposals(dir.path(), "not json", &fallback).unwrap();
        assert_eq!(mode, "heuristic");
        assert!(!filed.is_empty());
        assert_eq!(reject_all_proposals(dir.path()).unwrap(), filed.len());
    }
}
