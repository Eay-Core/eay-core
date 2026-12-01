//! Layer 2 — Summaries: one short LLM-written description per source file, stored as
//! `.eay/cortex/summaries/<path>.md` with the source hash it describes. Opt-in per project, with a
//! cost estimate first and a daily token cap. Only files whose hash changed are re-summarized.

use super::{cortex_dir, estimate_tokens, load_map, load_settings, write_atomic, CortexMap};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SUMMARIES_SUBDIR: &str = "summaries";
const USAGE_FILE: &str = "summaries-usage.json";
/// Source sent to the model per file; longer files are cut (head kept, where declarations live).
const MAX_SOURCE_CHARS: usize = 12_000;
/// Output tokens budgeted per summary in the estimate.
const OUTPUT_TOKENS_PER_FILE: u64 = 120;
/// Prompt overhead per request (instructions, path).
const PROMPT_OVERHEAD_TOKENS: u64 = 80;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Summary {
    pub text: String,
    pub source_hash: String,
    pub model: String,
    pub updated_at: f64,
    /// The source changed since this summary was written.
    pub stale: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SummaryEstimate {
    /// Files eligible for a summary (parsed languages only).
    pub files: usize,
    /// Of those, how many have no summary or a stale one.
    pub pending: usize,
    pub summarized: usize,
    pub estimated_input_tokens: u64,
    pub estimated_output_tokens: u64,
    pub daily_cap: u64,
    pub used_today: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DailyUsage {
    day: String,
    tokens: u64,
}

fn summary_path(root: &Path, rel: &str) -> PathBuf {
    cortex_dir(root).join(SUMMARIES_SUBDIR).join(format!("{rel}.md"))
}

/// Reads a saved summary. With `current_hash`, `stale` reports whether the source changed since.
pub fn read_summary(root: &Path, rel: &str, current_hash: Option<&str>) -> Option<Summary> {
    let text = std::fs::read_to_string(summary_path(root, rel)).ok()?;
    let rest = text.strip_prefix("---\n")?;
    let (meta, body) = rest.split_once("\n---\n")?;
    let meta: serde_json::Value = serde_json::from_str(meta.trim()).ok()?;
    let source_hash = meta["source_hash"].as_str().unwrap_or("").to_string();
    Some(Summary {
        text: body.trim().to_string(),
        stale: current_hash.is_some_and(|h| h != source_hash),
        source_hash,
        model: meta["model"].as_str().unwrap_or("").to_string(),
        updated_at: meta["updated_at"].as_f64().unwrap_or(0.0),
    })
}

pub fn write_summary(root: &Path, rel: &str, source_hash: &str, model: &str, text: &str) -> Result<(), String> {
    if rel.split('/').any(|p| p == ".." || p.is_empty()) {
        return Err("Invalid path".into());
    }
    let meta = serde_json::json!({ "source_hash": source_hash, "model": model, "updated_at": crate::store::now() });
    write_atomic(&summary_path(root, rel), format!("---\n{meta}\n---\n{}\n", text.trim()).as_bytes())
}

/// Files that should have a summary: parsed source files that have none, or a stale one.
pub fn pending_files(root: &Path, map: &CortexMap) -> Vec<String> {
    map.files
        .iter()
        .filter(|(_, f)| f.lang.is_some())
        .filter(|(p, f)| read_summary(root, p, Some(&f.hash)).is_none_or(|s| s.stale))
        .map(|(p, _)| p.clone())
        .collect()
}

pub fn estimate(root: &Path) -> SummaryEstimate {
    let map = load_map(root).unwrap_or_default();
    let eligible: Vec<_> = map.files.iter().filter(|(_, f)| f.lang.is_some()).collect();
    let pending = pending_files(root, &map);
    let input: u64 = pending
        .iter()
        .filter_map(|p| map.files.get(p))
        .map(|f| (f.size as usize).min(MAX_SOURCE_CHARS).div_ceil(4) as u64 + PROMPT_OVERHEAD_TOKENS)
        .sum();
    let settings = load_settings(root);
    SummaryEstimate {
        files: eligible.len(),
        summarized: eligible.len() - pending.len(),
        pending: pending.len(),
        estimated_input_tokens: input,
        estimated_output_tokens: pending.len() as u64 * OUTPUT_TOKENS_PER_FILE,
        daily_cap: settings.summaries_daily_token_cap,
        used_today: used_today(root),
    }
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub fn used_today(root: &Path) -> u64 {
    std::fs::read_to_string(cortex_dir(root).join(USAGE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<DailyUsage>(&t).ok())
        .filter(|u| u.day == today())
        .map_or(0, |u| u.tokens)
}

pub fn add_usage(root: &Path, tokens: u64) {
    let u = DailyUsage { day: today(), tokens: used_today(root) + tokens };
    if let Ok(json) = serde_json::to_string(&u) {
        let _ = write_atomic(&cortex_dir(root).join(USAGE_FILE), json.as_bytes());
    }
}

/// The prompt for one file. Kept short: the model sees the path, the symbols and the head of the file.
pub fn summary_prompt(rel: &str, source: &str) -> String {
    let clipped: String = source.chars().take(MAX_SOURCE_CHARS).collect();
    format!(
        "Summarize this source file for a teammate who has not read it, in at most 3 short sentences:\n\
         what it is responsible for, its key entry points, and what it depends on.\n\
         No preamble, no Markdown headings, no code.\n\nFile: {rel}\n```\n{clipped}\n```"
    )
}

/// Approximate tokens a summary request will cost, for the daily cap.
pub fn request_cost(source: &str) -> u64 {
    estimate_tokens(&source.chars().take(MAX_SOURCE_CHARS).collect::<String>()) as u64 + PROMPT_OVERHEAD_TOKENS + OUTPUT_TOKENS_PER_FILE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cortex::refresh_map;
    use std::fs;

    #[test]
    fn summaries_round_trip_and_go_stale() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.rs"), "pub fn a() {}\n").unwrap();
        fs::write(dir.path().join("notes.md"), "# notes\n").unwrap();
        let (map, _) = refresh_map(dir.path()).unwrap();
        assert_eq!(pending_files(dir.path(), &map), ["src/a.rs"], "only parsed languages are summarized");

        let hash = map.files["src/a.rs"].hash.clone();
        write_summary(dir.path(), "src/a.rs", &hash, "mock", "Defines a().").unwrap();
        let s = read_summary(dir.path(), "src/a.rs", Some(&hash)).unwrap();
        assert_eq!((s.text.as_str(), s.stale), ("Defines a().", false));
        assert!(pending_files(dir.path(), &map).is_empty());

        fs::write(dir.path().join("src/a.rs"), "pub fn a() { b() }\n").unwrap();
        let (map, _) = refresh_map(dir.path()).unwrap();
        assert!(read_summary(dir.path(), "src/a.rs", Some(&map.files["src/a.rs"].hash)).unwrap().stale);
        assert_eq!(pending_files(dir.path(), &map), ["src/a.rs"]);
        assert!(write_summary(dir.path(), "../escape.rs", "h", "m", "x").is_err());
    }

    #[test]
    fn estimate_counts_pending_files_and_daily_usage() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.py"), "def a():\n    pass\n").unwrap();
        fs::write(dir.path().join("b.ts"), "export function b() {}\n").unwrap();
        refresh_map(dir.path()).unwrap();
        let e = estimate(dir.path());
        assert_eq!((e.files, e.pending, e.summarized), (2, 2, 0));
        assert!(e.estimated_input_tokens >= 2 * PROMPT_OVERHEAD_TOKENS);
        assert_eq!(e.estimated_output_tokens, 2 * OUTPUT_TOKENS_PER_FILE);

        add_usage(dir.path(), 500);
        add_usage(dir.path(), 250);
        assert_eq!(estimate(dir.path()).used_today, 750);
    }
}
