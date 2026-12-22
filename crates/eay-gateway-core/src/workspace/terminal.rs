//! Shell and interactive terminal command execution strictly confined to a project's root folder.

use super::{resolve, shown, DEFAULT_CMD_TIMEOUT_SECS, MAX_CMD_OUTPUT_BYTES, MAX_CMD_TIMEOUT_SECS};
use serde_json::{json, Value};
use std::path::Path;

/// Kills a command and everything it started when dropped before the command finished (a timeout, or
/// the request going away). `kill_on_drop` would stop only the shell itself.
struct KillTree(Option<u32>);

impl Drop for KillTree {
    fn drop(&mut self) {
        let Some(pid) = self.0 else { return };
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(pid) {
            use nix::{sys::signal, unistd::Pid};
            // The shell leads its own process group, so the group id is its pid.
            let _ = signal::killpg(Pid::from_raw(pid), signal::Signal::SIGKILL);
        }
        // shortcut: taskkill walks parent links, so a child whose parent already exited is missed;
        // use a job object if that shows up in practice.
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Runs `command` in the platform shell and collects its output; `None` when it timed out.
async fn run_shell(command: &str, dir: &Path, envs: &[(&str, &str)], timeout_secs: u64) -> Result<Option<std::process::Output>, String> {
    let (shell, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-lc") };
    let mut cmd = tokio::process::Command::new(shell);
    cmd.args([flag, command])
        .current_dir(dir)
        .envs(envs.iter().copied())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);

    let child = cmd.spawn().map_err(|e| format!("Failed to spawn command: {e}"))?;
    let mut tree = KillTree(child.id());
    match tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), child.wait_with_output()).await {
        Err(_) => Ok(None),
        Ok(result) => {
            // Finished on its own: anything it left in the background on purpose stays.
            tree.0 = None;
            result.map(Some).map_err(|e| format!("Command execution failed: {e}"))
        }
    }
}

/// Executes an interactive terminal command confined to `root` (with stateful `cd` support).
pub async fn exec_terminal(root: &str, command: &str, cwd: Option<&str>, timeout_secs: Option<u64>) -> Result<Value, String> {
    let command = command.trim();
    if command.is_empty() {
        return Err("command is required".into());
    }
    let root_path = Path::new(root).canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let rel_cwd = cwd.map(str::trim).unwrap_or("");
    let work_dir = if rel_cwd.is_empty() || rel_cwd == "." {
        root_path.clone()
    } else {
        let resolved = resolve(&root_path, rel_cwd)?;
        if !resolved.is_dir() {
            return Err(format!("Working directory '{}' is not a folder", shown(&root_path, &resolved)));
        }
        resolved
    };

    // Handle pure `cd` commands statefully while staying strictly confined inside `root_path`.
    let is_pure_cd = (command == "cd" || command.starts_with("cd "))
        && !command.contains("&&")
        && !command.contains("||")
        && !command.contains(';')
        && !command.contains('|');
    if is_pure_cd {
        let arg = command.strip_prefix("cd").unwrap_or("").trim().trim_matches('"').trim_matches('\'');
        let next_dir = if arg.is_empty() || arg == "~" || arg == "/" {
            root_path.clone()
        } else {
            let joined = work_dir.join(arg);
            let canonical = joined.canonicalize().map_err(|e| format!("cd: {arg}: {e}"))?;
            if !canonical.starts_with(&root_path) {
                return Err("cd: cannot leave the project root folder".into());
            }
            if !canonical.is_dir() {
                return Err(format!("cd: not a directory: {arg}"));
            }
            canonical
        };
        return Ok(json!({
            "ok": true,
            "command": command,
            "cwd": shown(&root_path, &next_dir),
            "stdout": "",
            "stderr": "",
            "exit_code": 0,
            "timed_out": false,
            "duration_ms": 0,
        }));
    }

    let timeout = timeout_secs.unwrap_or(DEFAULT_CMD_TIMEOUT_SECS).clamp(1, MAX_CMD_TIMEOUT_SECS);
    let started = std::time::Instant::now();

    let envs = [("CLICOLOR_FORCE", "1"), ("FORCE_COLOR", "1")];
    let output = run_shell(command, &work_dir, &envs, timeout).await?;
    let duration_ms = started.elapsed().as_millis() as u64;
    let cwd_shown = shown(&root_path, &work_dir);

    match output {
        None => Ok(json!({
            "ok": false,
            "command": command,
            "cwd": cwd_shown,
            "stdout": "",
            "stderr": format!("Command timed out after {timeout}s"),
            "exit_code": 124,
            "timed_out": true,
            "duration_ms": duration_ms,
        })),
        Some(output) => {
            let exit_code = output.status.code().unwrap_or(-1);
            let mut stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let mut stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            if stdout.len() > MAX_CMD_OUTPUT_BYTES {
                let cut = stdout.floor_char_boundary(MAX_CMD_OUTPUT_BYTES);
                stdout.truncate(cut);
                stdout.push_str("\n… stdout truncated at 64 KB\n");
            }
            if stderr.len() > MAX_CMD_OUTPUT_BYTES {
                let cut = stderr.floor_char_boundary(MAX_CMD_OUTPUT_BYTES);
                stderr.truncate(cut);
                stderr.push_str("\n… stderr truncated at 64 KB\n");
            }
            Ok(json!({
                "ok": exit_code == 0,
                "command": command,
                "cwd": cwd_shown,
                "stdout": stdout,
                "stderr": stderr,
                "exit_code": exit_code,
                "timed_out": false,
                "duration_ms": duration_ms,
            }))
        }
    }
}

/// Runs a shell command for the `eay_project/run_command` LLM tool.
pub(crate) async fn run_shell_command(root: &Path, args: &Value) -> Result<String, String> {
    let root = root.canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let command = args["command"].as_str().unwrap_or("").trim();
    if command.is_empty() {
        return Err("command is required".into());
    }
    let cwd = resolve(&root, args["cwd"].as_str().unwrap_or(""))?;
    if !cwd.is_dir() {
        return Err(format!("Working directory '{}' does not exist", shown(&root, &cwd)));
    }
    let timeout_secs = args["timeout_secs"].as_u64().unwrap_or(DEFAULT_CMD_TIMEOUT_SECS).clamp(1, MAX_CMD_TIMEOUT_SECS);

    let output =
        run_shell(command, &cwd, &[], timeout_secs).await?.ok_or_else(|| format!("Command timed out after {timeout_secs}s: {command}"))?;

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let mut combined = String::new();
    combined.push_str(&format!("$ {command}\nexit_code: {exit_code}\n"));
    if !stdout.trim().is_empty() {
        combined.push_str("\n--- stdout ---\n");
        combined.push_str(stdout.trim_end());
        combined.push('\n');
    }
    if !stderr.trim().is_empty() {
        combined.push_str("\n--- stderr ---\n");
        combined.push_str(stderr.trim_end());
        combined.push('\n');
    }
    if combined.len() > MAX_CMD_OUTPUT_BYTES {
        let cut = combined.floor_char_boundary(MAX_CMD_OUTPUT_BYTES);
        combined.truncate(cut);
        combined.push_str("\n… output truncated at 64 KB\n");
    }
    Ok(combined)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Starts a background `sleep` that writes its pid to `pid`, then waits for it.
    const SPAWNS_A_CHILD: &str = "(sleep 47 & echo $! > pid; wait) & wait";

    async fn child_pid(dir: &Path) -> nix::unistd::Pid {
        for _ in 0..200 {
            if let Some(pid) = std::fs::read_to_string(dir.join("pid")).ok().and_then(|s| s.trim().parse().ok()) {
                return nix::unistd::Pid::from_raw(pid);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the child never started");
    }

    async fn assert_gone(pid: nix::unistd::Pid) {
        for _ in 0..100 {
            if nix::sys::signal::kill(pid, None).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("process {pid} is still running");
    }

    #[tokio::test]
    async fn a_timeout_kills_everything_the_command_started() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let out = exec_terminal(root, SPAWNS_A_CHILD, None, Some(3)).await.unwrap();
        assert_eq!((&out["timed_out"], &out["exit_code"]), (&json!(true), &json!(124)));
        assert_gone(child_pid(dir.path()).await).await;

        std::fs::remove_file(dir.path().join("pid")).unwrap();
        let err = run_shell_command(dir.path(), &json!({ "command": SPAWNS_A_CHILD, "timeout_secs": 3 })).await.unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert_gone(child_pid(dir.path()).await).await;
    }

    #[tokio::test]
    async fn dropping_the_request_kills_everything_the_command_started() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap().to_string();
        let request = tokio::spawn(async move { exec_terminal(&root, SPAWNS_A_CHILD, None, Some(60)).await });
        let pid = child_pid(dir.path()).await;
        request.abort();
        assert_gone(pid).await;
    }
}
