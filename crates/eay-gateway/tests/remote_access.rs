//! Who may use this machine's projects, assistant and admin API. In its own file because it sets the
//! admin token variable, which every request in the process reads.

// Test-only file: a failed unwrap is a failed test, which is what we want.
#![allow(clippy::unwrap_used)]

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
    Router,
};
use eay_gateway::core::{GatewayEngine, GatewayStore};
use eay_gateway::gateway_router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::net::SocketAddr;
use tower::ServiceExt;

const LOCAL: &str = "127.0.0.1:5000";
const MAPPED: &str = "[::ffff:127.0.0.1]:5000";
const REMOTE: &str = "192.0.2.7:5000";

async fn send(app: &Router, peer: &str, method: &str, uri: &str, headers: &[(&str, &str)], body: Value) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut req = req.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Whether a chat request was let in. No provider is connected, so an accepted one fails later.
async fn admitted(app: &Router, peer: &str, model: &str, headers: &[(&str, &str)]) -> bool {
    let body = json!({ "model": model, "messages": [{ "role": "user", "content": "hi" }] });
    let (status, body) = send(app, peer, "POST", "/v1/chat/completions", headers, body).await;
    assert_ne!(status, StatusCode::NOT_FOUND, "{body}");
    assert_ne!(status, StatusCode::UNAUTHORIZED, "{body}");
    status != StatusCode::FORBIDDEN
}

#[tokio::test]
async fn only_admin_callers_and_linked_keys_reach_this_machine() {
    std::env::remove_var("EAY_GATEWAY_ADMIN_TOKEN");
    std::env::remove_var("EAY_GATEWAY_ADMIN_READ_TOKEN");
    let dir = tempfile::tempdir().unwrap();
    let engine = GatewayEngine::new(GatewayStore::new(dir.path()).unwrap());
    eay_gateway::core::control::seed_assistant(&engine.store).unwrap();
    let app = gateway_router(engine);
    let host = ("host", "localhost:20129");

    // Without a token, "local" means the connection, not only the Host header.
    for (peer, status) in [(LOCAL, StatusCode::OK), (MAPPED, StatusCode::OK), (REMOTE, StatusCode::FORBIDDEN)] {
        assert_eq!(send(&app, peer, "GET", "/gateway/projects", &[host], json!({})).await.0, status, "{peer}");
    }

    // HTTP/2 has no Host header: the name is in the URI.
    for (host, status) in [("localhost:20129", StatusCode::OK), ("gw.example.com", StatusCode::FORBIDDEN)] {
        let uri = format!("http://{host}/gateway/projects");
        assert_eq!(send(&app, LOCAL, "GET", &uri, &[], json!({})).await.0, status, "{host}");
    }

    let new_project = json!({ "name": "shop" });
    let (_, made) = send(&app, LOCAL, "POST", "/gateway/projects", &[host], new_project).await;
    let id = made["project"]["id"].as_str().unwrap().to_string();
    let mut bearer = Vec::new();
    for name in ["plain", "linked"] {
        let (_, key) = send(&app, LOCAL, "POST", "/gateway/keys", &[host], json!({ "name": name })).await;
        bearer.push(format!("Bearer {}", key["key"]["key"].as_str().unwrap()));
        if name == "linked" {
            let uri = format!("/gateway/keys/{}/project", key["key"]["id"].as_str().unwrap());
            assert_eq!(send(&app, LOCAL, "PUT", &uri, &[host], json!({ "project": id })).await.0, StatusCode::OK);
        }
    }
    let (plain, linked) = (("authorization", bearer[0].as_str()), ("authorization", bearer[1].as_str()));
    let project = ("x-eay-project", id.as_str());
    let session = ("x-eay-session-id", "s1");

    assert!(admitted(&app, LOCAL, "auto", &[host, project, session]).await);
    assert!(admitted(&app, LOCAL, "agent/eay-assistant", &[host]).await);
    assert!(admitted(&app, REMOTE, "auto", &[host]).await, "plain chat stays open");
    assert!(admitted(&app, REMOTE, "auto", &[host, linked]).await, "the owner linked this key");
    assert!(!admitted(&app, REMOTE, "auto", &[host, project]).await);
    assert!(!admitted(&app, REMOTE, "auto", &[host, plain, project]).await);
    assert!(!admitted(&app, REMOTE, "auto", &[host, session]).await, "the session's project counts too");
    assert!(!admitted(&app, REMOTE, "agent/eay-assistant", &[host]).await);
    assert!(!admitted(&app, REMOTE, "agent/eay-assistant", &[host, linked]).await);

    // With a token, only the token counts: a proxy on this machine makes every caller look local.
    std::env::set_var("EAY_GATEWAY_ADMIN_TOKEN", "full");
    std::env::set_var("EAY_GATEWAY_ADMIN_READ_TOKEN", "read");
    for peer in [LOCAL, REMOTE] {
        for (token, ok) in [(None, false), (Some("wrong"), false), (Some("read"), false), (Some("full"), true)] {
            let mut headers = vec![host, plain, project];
            headers.extend(token.map(|t| ("x-admin-token", t)));
            assert_eq!(admitted(&app, peer, "auto", &headers).await, ok, "{peer} {token:?}");
            assert_eq!(admitted(&app, peer, "agent/eay-assistant", &headers).await, ok, "{peer} {token:?}");
        }
        assert!(admitted(&app, peer, "auto", &[host, linked]).await);
    }
}
