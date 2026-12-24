//! Starts the real gateway through the Windows login launcher, with its own folder and port.
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use std::net::{TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const LAUNCHER: &str = env!("EAY_GATEWAY_LAUNCHER");

struct Login {
    dir: tempfile::TempDir,
    launcher: Child,
    port: u16,
}

impl Login {
    /// Copies both programs, so an update marker reaches only this gateway.
    fn start(options: &[&str], data: Option<&Path>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (exe, launcher) = (dir.path().join("eay-gateway.exe"), dir.path().join("login.exe"));
        std::fs::copy(env!("CARGO_BIN_EXE_eay-gateway"), &exe).unwrap();
        std::fs::copy(LAUNCHER, &launcher).unwrap();
        let port = free_port();
        let data = data.map_or(dir.path().join("my data"), PathBuf::from);
        let launcher =
            Command::new(launcher).arg(exe).args(["--port", &port.to_string(), "--data-dir"]).arg(data).args(options).spawn().unwrap();
        Self { dir, launcher, port }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("login.log")).unwrap_or_default()
    }

    fn wait_for_log(&self, text: &str, times: usize) {
        wait(&format!("{text:?} {times} times in the log"), || self.log().matches(text).count() >= times);
    }

    /// The gateway writes to the log for as long as it runs, so nobody else can have it alone until then.
    fn wait_until_gateway_is_gone(&self) {
        let log = self.dir.path().join("login.log");
        wait("the gateway to stop", || std::fs::OpenOptions::new().write(true).share_mode(0).open(&log).is_ok());
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        let _ = self.launcher.kill();
        let _ = self.launcher.wait();
        // Gives the gateway time to stop, so its folder can be removed.
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_launcher_is_a_program_without_a_console() {
    let exe = std::fs::read(LAUNCHER).unwrap();
    let pe = u32::from_le_bytes(exe[0x3c..0x40].try_into().unwrap()) as usize;
    let subsystem = u16::from_le_bytes(exe[pe + 0x5c..pe + 0x5e].try_into().unwrap());
    assert_eq!(subsystem, 2, "2 is a GUI program, 3 opens a console window");
}

#[test]
fn an_updated_gateway_starts_again_and_still_stops_with_the_launcher() {
    let mut login = Login::start(&[], None);
    login.wait_for_log(" listening on ", 1);

    std::fs::write(login.dir.path().join("eay-gateway.restart"), "").unwrap();
    login.wait_for_log(" listening on ", 2);
    assert!(login.launcher.try_wait().unwrap().is_none(), "the task must keep running with the gateway");
    assert!(TcpStream::connect(("127.0.0.1", login.port)).is_ok());

    // What `schtasks /End` does: it ends the launcher only.
    login.launcher.kill().unwrap();
    login.wait_until_gateway_is_gone();
    assert!(TcpStream::connect(("127.0.0.1", login.port)).is_err());
}

#[test]
fn a_gateway_that_waits_for_another_one_stops_with_the_launcher() {
    let first = Login::start(&[], None);
    first.wait_for_log(" listening on ", 1);
    let mut second = Login::start(&["--wait"], Some(&first.dir.path().join("my data")));
    second.wait_for_log("waiting for it to stop", 1);
    second.launcher.kill().unwrap();
    second.wait_until_gateway_is_gone();
}

#[test]
fn the_launcher_ends_with_the_code_of_the_gateway() {
    let mut login = Login::start(&["--bogus"], None);
    assert_eq!(login.launcher.wait().unwrap().code(), Some(2));
    assert!(login.log().contains("unknown argument: --bogus"), "{}", login.log());
}
