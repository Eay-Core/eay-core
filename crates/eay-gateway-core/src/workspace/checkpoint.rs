//! Lightweight Git plumbing file checkpoints (`refs/eay/checkpoints/<id>`) for 1-click time-travel
//! rollback of project files without polluting `git log`, `git stash`, or the user's staged index.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const REF_PREFIX: &str = "refs/eay/checkpoints/";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileCheckpoint {
    pub id: String,
    pub commit_sha: String,
    pub label: String,
    pub session_id: Option<String>,
    pub message_id: Option<String>,
    pub created_at: f64,
}

fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn run_git_env(dir: &Path, args: &[&str], extra_env: &[(&str, &Path)]) -> Result<std::process::Output, String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(dir).stdin(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().map_err(|e| format!("git failed: {e}"))
}

fn resolve_git_dir(root: &Path) -> Result<PathBuf, String> {
    let out = run_git_env(root, &["rev-parse", "--git-dir"], &[])?;
    if !out.status.success() {
        return Err("Project folder is not a Git repository".into());
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let p = Path::new(&raw);
    Ok(if p.is_absolute() { p.to_path_buf() } else { root.join(p) })
}

/// Snapshots the entire working tree (tracked + untracked files, excluding ignored build dirs and `.eay/`)
/// into a hidden ref `refs/eay/checkpoints/<id>` using a temporary `GIT_INDEX_FILE` so the user's real
/// index/staging area is never modified.
pub fn create_checkpoint(
    project_root: &str,
    label: Option<&str>,
    session_id: Option<&str>,
    message_id: Option<&str>,
) -> Result<FileCheckpoint, String> {
    let root = super::canonical_root(Path::new(project_root)).map_err(|e| format!("Invalid project root: {e}"))?;
    let git_dir = resolve_git_dir(&root)?;

    let ts = now_secs();
    let id = format!("chk_{}_{}", ts as u64, &uuid::Uuid::new_v4().simple().to_string()[..6]);
    let tmp_index = git_dir.join(format!("eay_tmp_index_{id}"));

    // Seed temp index from real index if one exists
    let real_index = git_dir.join("index");
    if real_index.is_file() {
        let _ = fs::copy(&real_index, &tmp_index);
    }

    let result = (|| -> Result<FileCheckpoint, String> {
        let env = [("GIT_INDEX_FILE", tmp_index.as_path())];
        let add_out = run_git_env(&root, &["add", "-A", "--", ".", ":!.eay"], &env)?;
        if !add_out.status.success() {
            return Err(format!("checkpoint git add failed: {}", String::from_utf8_lossy(&add_out.stderr).trim()));
        }

        let tree_out = run_git_env(&root, &["write-tree"], &env)?;
        if !tree_out.status.success() {
            return Err(format!("checkpoint write-tree failed: {}", String::from_utf8_lossy(&tree_out.stderr).trim()));
        }
        let tree_sha = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();

        let clean_label = label.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Turn snapshot");
        let meta_json = serde_json::json!({
            "id": id,
            "label": clean_label,
            "session_id": session_id,
            "message_id": message_id,
            "created_at": ts,
        })
        .to_string();

        let commit_out = Command::new("git")
            .args(["commit-tree", &tree_sha, "-m", &meta_json])
            .current_dir(&root)
            .env("GIT_AUTHOR_NAME", "EAY Checkpoint")
            .env("GIT_AUTHOR_EMAIL", "checkpoint@eay.local")
            .env("GIT_COMMITTER_NAME", "EAY Checkpoint")
            .env("GIT_COMMITTER_EMAIL", "checkpoint@eay.local")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("commit-tree failed: {e}"))?;
        if !commit_out.status.success() {
            return Err(format!("checkpoint commit-tree failed: {}", String::from_utf8_lossy(&commit_out.stderr).trim()));
        }
        let commit_sha = String::from_utf8_lossy(&commit_out.stdout).trim().to_string();

        let ref_name = format!("{REF_PREFIX}{id}");
        let ref_out = run_git_env(&root, &["update-ref", &ref_name, &commit_sha], &[])?;
        if !ref_out.status.success() {
            return Err(format!("checkpoint update-ref failed: {}", String::from_utf8_lossy(&ref_out.stderr).trim()));
        }

        Ok(FileCheckpoint {
            id: id.clone(),
            commit_sha,
            label: clean_label.to_string(),
            session_id: session_id.map(String::from),
            message_id: message_id.map(String::from),
            created_at: ts,
        })
    })();

    let _ = fs::remove_file(&tmp_index);
    result
}

/// Lists stored checkpoints newest-first (up to `limit`).
pub fn list_checkpoints(project_root: &str, session_id: Option<&str>, limit: usize) -> Result<Vec<FileCheckpoint>, String> {
    let root = super::canonical_root(Path::new(project_root)).map_err(|e| format!("Invalid project root: {e}"))?;
    let _ = resolve_git_dir(&root)?;

    let out = run_git_env(
        &root,
        &[
            "for-each-ref",
            "--sort=-creatordate",
            &format!("--count={}", limit.clamp(1, 200)),
            "--format=%(refname:short)\t%(objectname)\t%(contents:subject)",
            REF_PREFIX,
        ],
        &[],
    )?;
    if !out.status.success() {
        return Ok(Vec::new());
    }

    let mut list = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(_ref_short), Some(sha), Some(subj)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(subj) {
            let chk = FileCheckpoint {
                id: val["id"].as_str().unwrap_or("").to_string(),
                commit_sha: sha.trim().to_string(),
                label: val["label"].as_str().unwrap_or("Checkpoint").to_string(),
                session_id: val["session_id"].as_str().map(String::from),
                message_id: val["message_id"].as_str().map(String::from),
                created_at: val["created_at"].as_f64().unwrap_or(0.0),
            };
            if chk.id.is_empty() {
                continue;
            }
            if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
                if chk.session_id.as_deref() != Some(sid) {
                    continue;
                }
            }
            list.push(chk);
        }
    }
    list.sort_by(|a, b| b.created_at.partial_cmp(&a.created_at).unwrap_or(std::cmp::Ordering::Equal));
    Ok(list)
}

/// Restores working tree files to match `checkpoint_id` after taking an automatic safety backup checkpoint.
pub fn restore_checkpoint(project_root: &str, checkpoint_id: &str) -> Result<(FileCheckpoint, usize), String> {
    let root = super::canonical_root(Path::new(project_root)).map_err(|e| format!("Invalid project root: {e}"))?;
    let _ = resolve_git_dir(&root)?;

    let ref_name = format!("{REF_PREFIX}{}", checkpoint_id.trim());
    let verify = run_git_env(&root, &["rev-parse", "--verify", &ref_name], &[])?;
    if !verify.status.success() {
        return Err(format!("Checkpoint '{checkpoint_id}' not found"));
    }
    let target_sha = String::from_utf8_lossy(&verify.stdout).trim().to_string();

    // 1. Create automatic undo backup checkpoint before mutating files
    let undo_backup = create_checkpoint(&root.to_string_lossy(), Some("Auto-backup before restore"), None, None)?;

    // 2. List files in target checkpoint tree vs current working tree so newly added files are also removed
    let target_files_out = run_git_env(&root, &["ls-tree", "-r", "--name-only", &target_sha], &[])?;
    let target_files: std::collections::HashSet<String> =
        String::from_utf8_lossy(&target_files_out.stdout).lines().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();

    let current_files_out = run_git_env(&root, &["ls-files", "--cached", "--others", "--exclude-standard"], &[])?;
    let mut removed_extra = 0usize;
    for rel in String::from_utf8_lossy(&current_files_out.stdout).lines() {
        let rel = rel.trim();
        if rel.is_empty() || rel.starts_with(".eay/") || rel == ".eay" {
            continue;
        }
        if !target_files.contains(rel) {
            let full = root.join(rel);
            if full.is_file() && fs::remove_file(&full).is_ok() {
                removed_extra += 1;
            }
        }
    }

    // 3. Checkout all files from target_sha into working tree (only when tree is non-empty)
    if !target_files.is_empty() {
        let co = run_git_env(&root, &["checkout", &target_sha, "--", "."], &[])?;
        if !co.status.success() {
            return Err(format!("Failed to restore files from checkpoint: {}", String::from_utf8_lossy(&co.stderr).trim()));
        }
        // Unstage anything `git checkout <sha> -- .` staged into real index so working state stays clean
        let _ = run_git_env(&root, &["reset", "-q", "HEAD"], &[]);
    }

    Ok((undo_backup, target_files.len() + removed_extra))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_list_and_restore_checkpoint_reverts_modified_and_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(run_git_env(root, &["init", "-b", "main"], &[]).unwrap().status.success());
        assert!(run_git_env(root, &["config", "user.email", "t@eay.dev"], &[]).unwrap().status.success());
        assert!(run_git_env(root, &["config", "user.name", "Test"], &[]).unwrap().status.success());
        // Windows runners default to autocrlf=true, which rewrites restored files with \r\n.
        assert!(run_git_env(root, &["config", "core.autocrlf", "false"], &[]).unwrap().status.success());
        fs::write(root.join("main.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
        assert!(run_git_env(root, &["add", "."], &[]).unwrap().status.success());
        assert!(run_git_env(root, &["commit", "-m", "init"], &[]).unwrap().status.success());

        let root_str = root.to_string_lossy().to_string();
        let chk = create_checkpoint(&root_str, Some("Before agent refactor"), Some("ws_1"), Some("msg_1")).unwrap();

        // Agent modifies main.rs and creates a broken new file
        fs::write(root.join("main.rs"), "BROKEN CODE\n").unwrap();
        fs::write(root.join("oops.rs"), "delete me on rollback\n").unwrap();

        let listed = list_checkpoints(&root_str, Some("ws_1"), 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, chk.id);

        let (undo, _) = restore_checkpoint(&root_str, &chk.id).unwrap();
        assert!(!undo.id.is_empty());
        assert_eq!(fs::read_to_string(root.join("main.rs")).unwrap(), "fn main() { println!(\"v1\"); }\n");
        assert!(!root.join("oops.rs").exists());
    }
}
