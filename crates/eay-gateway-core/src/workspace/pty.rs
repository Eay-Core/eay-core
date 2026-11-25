//! Real interactive shell (PTY) that starts in a project's folder, for the workspace terminal.

use super::resolve;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::path::Path;

/// Owns the shell process and the PTY master; killing or dropping it ends the session.
pub struct PtyHandle {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl PtyHandle {
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.master.resize(size(cols, rows)).map_err(|e| e.to_string())
    }

    /// Exit code if the shell has already exited.
    pub fn exit_code(&mut self) -> Option<u32> {
        self.child.try_wait().ok().flatten().map(|s| s.exit_code())
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Shell handle plus its blocking output reader and input writer.
pub type PtySession = (PtyHandle, Box<dyn Read + Send>, Box<dyn Write + Send>);

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows.clamp(2, 500), cols: cols.clamp(2, 1000), pixel_width: 0, pixel_height: 0 }
}

/// Spawns the user's login shell in `root`/`cwd`. Returns the handle plus blocking output reader
/// and input writer. Note: like the old one-shot exec, a shell can `cd` anywhere; only the start
/// folder is confined.
pub fn spawn_pty(
    root: &str,
    cwd: Option<&str>,
    cols: u16,
    rows: u16,
) -> Result<PtySession, String> {
    let root = Path::new(root).canonicalize().map_err(|e| format!("Project folder unavailable: {e}"))?;
    let dir = resolve(&root, cwd.unwrap_or(""))?;
    if !dir.is_dir() {
        return Err("Working directory is not a folder".into());
    }
    let pair = native_pty_system().openpty(size(cols, rows)).map_err(|e| format!("Failed to open PTY: {e}"))?;

    let mut cmd = if cfg!(windows) {
        CommandBuilder::new(std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into()))
    } else {
        let shell = std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "/bin/sh".into());
        let mut c = CommandBuilder::new(shell);
        c.arg("-l");
        c
    };
    cmd.cwd(&dir);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");

    let child = pair.slave.spawn_command(cmd).map_err(|e| format!("Failed to start shell: {e}"))?;
    // Drop our copy of the slave so the reader sees EOF when the shell exits.
    drop(pair.slave);
    let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    Ok((PtyHandle { master: pair.master, child }, reader, writer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn shell_runs_in_project_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let (mut pty, mut reader, mut writer) = spawn_pty(dir.path().to_str().unwrap(), Some("sub"), 80, 24).unwrap();
        writer.write_all(b"pwd; exit\n").unwrap();
        let mut out = String::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(out.contains("/sub"), "{out}");
        pty.kill();
    }

    #[test]
    fn rejects_escape_from_root() {
        let dir = tempfile::tempdir().unwrap();
        assert!(spawn_pty(dir.path().to_str().unwrap(), Some("../"), 80, 24).is_err());
    }
}
