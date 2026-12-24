//! Starts the real binary with its own folder and port, and checks how it switches to an updated one.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn request(port: u16, text: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(text.as_bytes()).unwrap();
    s
}

/// Runs the gateway; the channel gets a line each time it listens or waits.
fn start(exe: &Path, data: &Path, port: u16, options: &[&str]) -> (Child, mpsc::Receiver<String>) {
    let mut gateway =
        Command::new(exe).args(["--port", &port.to_string(), "--data-dir"]).arg(data).args(options).stderr(Stdio::piped()).spawn().unwrap();
    let (tx, started) = mpsc::channel();
    let stderr = gateway.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if line.contains(" listening on ") || line.contains("waiting for it to stop") {
                let _ = tx.send(line);
            }
        }
    });
    (gateway, started)
}

#[test]
fn a_login_gateway_waits_for_the_running_one_and_takes_over() {
    let dir = tempfile::tempdir().unwrap();
    let exe = &dir.path().join("eay-gateway");
    std::fs::copy(env!("CARGO_BIN_EXE_eay-gateway"), exe).unwrap();
    let data = &dir.path().join("data");
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let long = Duration::from_secs(60);
    let (mut app, app_started) = start(exe, data, port, &[]);
    app_started.recv_timeout(long).unwrap();

    // Apps rely on this code to use the running gateway instead.
    let (mut second, _lines) = start(exe, data, port, &[]);
    assert_eq!(second.wait().unwrap().code(), Some(3));

    let (mut login, login_started) = start(exe, data, port, &["--wait"]);
    assert!(login_started.recv_timeout(long).unwrap().contains("waiting for it to stop"));
    assert!(login_started.recv_timeout(Duration::from_secs(5)).is_err(), "it says so once and keeps waiting");
    std::fs::write(exe.with_file_name("eay-gateway.restart"), "").unwrap();
    assert!(login_started.recv_timeout(long).unwrap().contains("waiting for it to stop"), "an update starts it afresh");
    assert!(login.try_wait().unwrap().is_none());

    app.kill().unwrap();
    app.wait().unwrap();
    assert!(login_started.recv_timeout(long).unwrap().contains(" listening on "));
    login.kill().unwrap();
    login.wait().unwrap();
}

#[test]
fn an_updated_gateway_restarts_only_after_running_work_is_done() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("eay-gateway");
    std::fs::copy(env!("CARGO_BIN_EXE_eay-gateway"), &exe).unwrap();
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (mut gateway, started) = start(&exe, &dir.path().join("data"), port, &[]);
    started.recv_timeout(Duration::from_secs(60)).unwrap();

    // An app that stays connected, and a request whose provider takes its time.
    let events = request(port, "GET /gateway/events HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let provider = TcpListener::bind("127.0.0.1:0").unwrap();
    let body = format!(r#"{{"api_key":"sk-test","base_url":"http://{}/v1"}}"#, provider.local_addr().unwrap());
    let mut working = request(
        port,
        &format!(
            "POST /gateway/providers/openai/connect HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    let (upstream, _) = provider.accept().unwrap();

    std::fs::write(dir.path().join("eay-gateway.restart"), "").unwrap();
    assert!(started.recv_timeout(Duration::from_secs(8)).is_err(), "it restarted while a request was running");

    drop((upstream, provider));
    let mut answer = String::new();
    working.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 "), "the request got its answer: {answer}");
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    assert!(gateway.try_wait().unwrap().is_none(), "it keeps its process id, so launchd and systemd do not see an exit");
    // It must not restart again because of the same marker.
    assert!(started.recv_timeout(Duration::from_secs(8)).is_err());

    // The next update finds no app connected at all.
    drop(events);
    std::fs::write(dir.path().join("eay-gateway.restart"), "").unwrap();
    started.recv_timeout(Duration::from_secs(60)).unwrap();

    gateway.kill().unwrap();
    gateway.wait().unwrap();
}
