//! `eay-gateway-login.exe`: starts the gateway at login on Windows without a window, and again after an
//! update. `build.rs` compiles this file and `eay-gateway service install` writes the program to disk.
//!
//! Usage: `eay-gateway-login.exe <gateway.exe> [gateway options…]`
//!
//! Windows opens a window for every console program the Task Scheduler starts, before that program can do
//! anything about it. So the task starts this one, which has no console, and it gives the gateway a
//! hidden one. The gateway needs a console: without it, each `git` it runs would open its own window.
#![windows_subsystem = "windows"]
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{Error, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Same as `RESTART_EXIT_CODE` in main.rs.
const RESTART_EXIT_CODE: i32 = 75;

fn main() {
    std::process::exit(run().unwrap_or(1));
}

fn run() -> Result<i32, Error> {
    // Holds the output since the last login.
    let mut log = File::create(std::env::current_exe()?.with_extension("log"))?;
    let result = supervise(&log);
    if let Err(e) = &result {
        writeln!(log, "cannot run the gateway: {e}")?;
    }
    result
}

fn supervise(log: &File) -> Result<i32, Error> {
    let mut args = std::env::args_os().skip(1);
    let gateway = args.next().ok_or_else(|| Error::other("no program given"))?;
    let options: Vec<_> = args.collect();
    loop {
        let mut child = Command::new(&gateway)
            .arg("--supervised")
            .args(&options)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()?;
        // The gateway stops when this pipe closes, which Windows does when the task is ended.
        // Taken out of `child` because `wait` closes it otherwise.
        let _stop_on_exit = child.stdin.take();
        let code = child.wait()?.code().unwrap_or(1);
        if code != RESTART_EXIT_CODE {
            return Ok(code);
        }
    }
}
