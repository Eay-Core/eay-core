//! `connect` and `disconnect` through the real binary and the management routes, on throwaway folders.
#![allow(clippy::unwrap_used)]

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use eay_gateway::core::{GatewayEngine, GatewayStore};
use eay_gateway::gateway_router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use tower::ServiceExt;

/// Runs the binary with its own home folder; returns the exit code and everything it printed.
fn cli(home: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_eay-gateway"))
        .args(args)
        .env("HOME", home)
        .env("EAY_GATEWAY_PORT", "20555")
        .env("PATH", "")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
}

#[test]
fn the_command_connects_lists_and_disconnects() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let (code, out) = cli(home, &["connect", "codex"]);
    assert!(code == Some(1) && out.contains("not found on this computer"), "{out}");

    std::fs::create_dir(home.join(".codex")).unwrap();
    let config = home.join(".codex/config.toml");
    std::fs::write(&config, "model = \"gpt-6.1-terra\"\n").unwrap();
    let (code, out) = cli(home, &["connect", "codex", "--key", "gw-sk-1"]);
    assert!(code == Some(0) && !out.contains("gw-sk-1"), "{out}");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("http://127.0.0.1:20555/v1") && text.contains("gw-sk-1"), "{text}");
    let (_, out) = cli(home, &["connect"]);
    assert!(out.contains("claude-code  not installed") && out.contains("codex        connected"), "{out}");

    std::fs::write(&config, text.replace("20555", "3000")).unwrap();
    let (code, out) = cli(home, &["disconnect", "codex"]);
    assert!(code == Some(1) && out.contains("base_url") && out.contains("--force"), "{out}");
    assert_eq!(cli(home, &["disconnect", "codex", "--force"]).0, Some(0));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "model = \"gpt-6.1-terra\"\n");

    for wrong in [&["disconnect"][..], &["connect", "cursor"], &["disconnect", "codex"]] {
        assert_eq!(cli(home, wrong).0, Some(1), "{wrong:?}");
    }
    for wrong in [&["connect", "codex", "--key"][..], &["connect", "codex", "--force"], &["connect", "codex", "extra"]] {
        assert_eq!(cli(home, wrong).0, Some(2), "{wrong:?}");
    }
}

async fn send(app: &Router, method: &str, uri: &str, host: &str, token: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri).header("host", host).header("x-admin-token", token);
    let req = req.header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// The only test here that changes this process's variables; the other one starts its own process.
#[tokio::test]
async fn the_routes_do_the_same_for_admin_callers() {
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join("claude");
    std::fs::create_dir(&claude).unwrap();
    std::env::set_var("CLAUDE_CONFIG_DIR", &claude);
    std::env::set_var("CODEX_HOME", dir.path().join("codex"));
    std::env::set_var("EAY_GATEWAY_ADMIN_TOKEN", "full");
    std::env::set_var("EAY_GATEWAY_ADMIN_READ_TOKEN", "read");
    let app = gateway_router(GatewayEngine::new(GatewayStore::new(dir.path().join("data")).unwrap()));
    let (tools, local) = ("/gateway/integrations/tools", "127.0.0.1:20777");
    let connect = &format!("{tools}/claude-code/connect");
    let disconnect = &format!("{tools}/claude-code/disconnect");

    assert_eq!(send(&app, "POST", connect, local, "", json!({})).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, "POST", connect, local, "read", json!({})).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send(&app, "POST", connect, "gw.example.com", "full", json!({})).await.0, StatusCode::BAD_REQUEST);
    assert!(!claude.join("settings.json").exists());

    let (status, body) = send(&app, "POST", connect, local, "full", json!({ "key": "gw-sk-1" })).await;
    assert_eq!((status, &body["tool"]["state"]), (StatusCode::OK, &json!("connected")), "{body}");
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(claude.join("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["env"], json!({ "ANTHROPIC_BASE_URL": "http://127.0.0.1:20777", "ANTHROPIC_AUTH_TOKEN": "gw-sk-1" }));

    let (_, body) = send(&app, "GET", tools, local, "read", json!({})).await;
    assert_eq!((&body["tools"][0]["state"], &body["tools"][0]["managed"]), (&json!("connected"), &json!(true)), "{body}");
    assert!(!body.to_string().contains("gw-sk-1"), "keys are not listed");

    assert_eq!(send(&app, "POST", disconnect, local, "full", json!({})).await.1["tool"]["state"], "not_connected");
    assert_eq!(send(&app, "POST", disconnect, local, "full", json!({})).await.0, StatusCode::CONFLICT);
    assert_eq!(send(&app, "POST", &format!("{tools}/cursor/connect"), local, "full", json!({})).await.0, StatusCode::NOT_FOUND);
}
