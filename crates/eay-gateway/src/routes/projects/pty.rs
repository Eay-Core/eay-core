use super::*;
use crate::error::GatewayError;
use axum::{
    extract::{Path, Query, State},
    response::Response,
};
use eay_gateway_core::engine::GatewayEngine;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct PtyQuery {
    cwd: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

/// `GET /gateway/projects/:id/pty` (WebSocket) attaches to a real login shell started in the
/// project folder. Client sends text JSON `{"type":"input","data"}` / `{"type":"resize","cols","rows"}`;
/// server sends binary output frames and a final text `{"type":"exit","code"}`.
pub async fn handle_project_pty(
    State(engine): State<GatewayEngine>,
    Path(id): Path<String>,
    Query(q): Query<PtyQuery>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> Result<Response, GatewayError> {
    let root = project_root(&engine, &id)?;
    let (pty, reader, writer) = eay_gateway_core::workspace::spawn_pty(&root, q.cwd.as_deref(), q.cols.unwrap_or(80), q.rows.unwrap_or(24))
        .map_err(GatewayError::BadRequest)?;
    let work = engine.activity.begin_work();
    Ok(ws.on_upgrade(move |socket| async move {
        run_pty_socket(socket, pty, reader, writer).await;
        drop(work);
    }))
}

pub(super) async fn run_pty_socket(
    socket: axum::extract::ws::WebSocket,
    mut pty: eay_gateway_core::workspace::PtyHandle,
    mut reader: Box<dyn std::io::Read + Send>,
    mut writer: Box<dyn std::io::Write + Send>,
) {
    use axum::extract::ws::Message;
    use futures::{SinkExt, StreamExt};

    let (mut tx, mut rx) = socket.split();
    // PTY I/O is blocking, so each direction gets its own thread.
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(bytes) = in_rx.recv() {
            if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    });

    loop {
        tokio::select! {
            out = out_rx.recv() => match out {
                Some(bytes) => if tx.send(Message::Binary(bytes)).await.is_err() { break },
                None => {
                    // Output closed: the shell exited. Give it a moment to be reaped for the code.
                    let mut code = None;
                    for _ in 0..20 {
                        code = pty.exit_code();
                        if code.is_some() { break }
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    let _ = tx.send(Message::Text(json!({ "type": "exit", "code": code }).to_string())).await;
                    let _ = tx.close().await;
                    break;
                }
            },
            msg = rx.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    match v["type"].as_str() {
                        Some("input") => {
                            if let Some(d) = v["data"].as_str() {
                                let _ = in_tx.send(d.as_bytes().to_vec());
                            }
                        }
                        Some("resize") => {
                            let n = |k: &str| v[k].as_u64().and_then(|x| u16::try_from(x).ok());
                            if let (Some(c), Some(r)) = (n("cols"), n("rows")) {
                                let _ = pty.resize(c, r);
                            }
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Binary(b))) => { let _ = in_tx.send(b); }
                Some(Ok(_)) => {}
                _ => break,
            }
        }
    }
    pty.kill();
}
