//! Starts the real binary with its own folder and port, and checks that it stops when asked to.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn request(port: u16, line: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(format!("{line} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").as_bytes()).unwrap();
    s
}

/// Sends SIGTERM while an app follows events and a request waits for a `gh` command that takes
/// `gh_seconds`. Checks that the gateway exits in time and returns what the request got back.
fn stop_during_a_request(gh_seconds: u32) -> String {
    let dir = tempfile::tempdir().unwrap();
    let (gh, gh_started) = (dir.path().join("gh"), dir.path().join("gh-started"));
    std::fs::write(&gh, format!("#!/bin/sh\n: > '{}'\nexec /bin/sleep {gh_seconds}\n", gh_started.display())).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut gateway = Command::new(env!("CARGO_BIN_EXE_eay-gateway"))
        .args(["--port", &port.to_string(), "--data-dir"])
        .arg(dir.path().join("data"))
        .env("PATH", dir.path())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(gateway.stderr.take().unwrap()).lines().map_while(Result::ok);
    assert!(log.any(|l| l.contains(" listening on ")), "the gateway did not start");

    let mut events = request(port, "GET /gateway/events");
    let mut status = [0; 15];
    events.read_exact(&mut status).unwrap();
    assert_eq!(&status, b"HTTP/1.1 200 OK");
    let mut running = request(port, "POST /gateway/integrations/github/import-cli");
    let asked = Instant::now();
    while !gh_started.exists() {
        assert!(asked.elapsed() < Duration::from_secs(10), "the request did not reach gh");
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(Command::new("kill").arg(gateway.id().to_string()).status().unwrap().success());
    let asked = Instant::now();
    let exit = loop {
        if let Some(exit) = gateway.try_wait().unwrap() {
            break exit;
        }
        if asked.elapsed() > Duration::from_secs(10) {
            gateway.kill().unwrap();
            gateway.wait().unwrap();
            panic!("still running 10 seconds after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(exit.success(), "{exit}");
    println!("exited after {:?}", asked.elapsed());
    let mut answer = String::new();
    let _ = running.read_to_string(&mut answer);
    answer
}

#[test]
fn sigterm_stops_the_gateway_despite_an_event_stream_and_stuck_work() {
    assert_eq!(stop_during_a_request(30), "");
}

#[test]
fn sigterm_lets_a_running_request_finish() {
    let answer = stop_during_a_request(1);
    assert!(answer.starts_with("HTTP/1.1 "), "{answer}");
}
