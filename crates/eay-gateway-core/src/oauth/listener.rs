//! Ephemeral loopback HTTP listener that receives the browser OAuth redirect.

use super::*;
use crate::store::GatewayStore;
use reqwest::Client;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// ----------------------------------------------------------------------------
// Ephemeral OAuth Callback Listener
// ----------------------------------------------------------------------------
pub fn spawn_callback_listener(
    port: u16,
    session_id: String,
    provider: String,
    client: Client,
    mgr: OAuthManager,
    store: GatewayStore,
    target_account_id: Option<String>,
) {
    let listeners = mgr.listeners.clone();
    let task_listeners = listeners.clone();
    // A newer login replaces an older pending one on the same port.
    let previous = listeners.write().remove(&port);
    if let Some(old) = previous {
        old.abort();
    }
    let handle = tokio::spawn(async move {
        let addr = format!("127.0.0.1:{}", port);
        // The aborted task releases its socket asynchronously; retry briefly.
        let mut listener = None;
        for _ in 0..20 {
            match tokio::net::TcpListener::bind(&addr).await {
                Ok(l) => {
                    listener = Some(l);
                    break;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        let Some(listener) = listener else {
            tracing::warn!("[oauth] Could not bind callback listener on {} (port in use)", addr);
            return;
        };

        tracing::info!("[oauth] Callback listener waiting on http://{}/ for provider {}", addr, provider);

        let timeout = tokio::time::sleep(Duration::from_secs(900));
        tokio::pin!(timeout);

        loop {
            tokio::select! {
                _ = &mut timeout => {
                    tracing::info!("[oauth] Callback listener on {} timed out", addr);
                    break;
                }
                res = listener.accept() => {
                    if let Ok((mut stream, _)) = res {
                        let mut buffer = [0u8; 4096];
                        // Browsers open idle preconnects; don't let one block the real callback.
                        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer)).await;
                        if let Ok(Ok(n)) = read {
                            let req_text = String::from_utf8_lossy(&buffer[..n]);
                            let first_line = req_text.lines().next().unwrap_or("");
                            let method = first_line.split_whitespace().next().unwrap_or("");
                            if method == "OPTIONS" {
                                let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: *\r\nAccess-Control-Allow-Private-Network: true\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                let _ = stream.write_all(resp.as_bytes()).await;
                                let _ = stream.flush().await;
                                continue;
                            }
                            let path_and_query = first_line.split_whitespace().nth(1).unwrap_or("");

                            if let Some(pos) = path_and_query.find('?') {
                                let query = &path_and_query[pos + 1..];
                                let mut code: Option<String> = None;
                                let mut state: Option<String> = None;
                                let mut error: Option<String> = None;

                                for pair in query.split('&') {
                                    if let Some((k, v)) = pair.split_once('=') {
                                        let val = urlencoding_decode(v);
                                        if k == "code" {
                                            code = Some(val);
                                        } else if k == "state" {
                                            state = Some(val);
                                        } else if k == "error" || k == "error_description" {
                                            error = Some(val);
                                        }
                                    }
                                }

                                if let Some(err) = error {
                                    let body = format_oauth_result_page(false, &format!("Otorisasi dibatalkan: {}", err));
                                    let resp = format!("HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                    let _ = stream.flush().await;
                                    break;
                                }

                                // Zed sends `user_id` + an encrypted `access_token`, not a code.
                                // Trae hands back a refresh token in the query.
                                if provider == "trae" && code.is_none() && (query.contains("efreshToken=") || query.contains("refresh_token=") || query.contains("error")) {
                                    code = Some(query.to_string());
                                }
                                if provider == "zed" && code.is_none() && query.contains("access_token=") {
                                    code = Some(query.to_string());
                                }
                                if let Some(auth_code) = code {
                                    let effective_session = session_id.clone();
                                    // Cline's authorize URL takes no state, so it can't echo ours back.
                                    let exchange_res = if provider != "cline" && provider != "trae" && state.as_deref().is_some_and(|st| st != session_id) {
                                        Err(OAuthError::StateMismatch)
                                    } else { match provider.as_str() {
                                        "claude" => complete_claude_pkce_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref()).await,
                                        "codex" => complete_codex_pkce_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref()).await,
                                        "gemini-cli" => complete_gemini_cli_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref()).await,
                                        "antigravity" => complete_antigravity_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref()).await,
                                        "cline" => complete_cline_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref()).await,
                                        "trae" => trae::complete_trae_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref(), now_ms()).await,
                                        "zed" => zed::complete_zed_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref()).await,
                                        "opencode" => complete_opencode_pkce_flow(&client, &mgr, &store, &effective_session, &auth_code, target_account_id.as_deref()).await,
                                        _ => complete_generic_token_flow(&store, &provider, &auth_code, target_account_id.as_deref()).await,
                                    } };

                                    match exchange_res {
                                        Ok(_) => {
                                            let body = format_oauth_result_page(true, "Your account is now connected to eay-gateway.<br>You can close this tab and return to your app.");
                                            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Private-Network: true\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                                            let _ = stream.write_all(resp.as_bytes()).await;
                                            let _ = stream.flush().await;
                                            tracing::info!("[oauth] Callback completed successfully for {}", provider);
                                            break;
                                        }
                                        Err(err_msg) => {
                                            let body = format_oauth_result_page(false, &format!("Failed to connect account: {}", err_msg));
                                            let resp = format!("HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                                            let _ = stream.write_all(resp.as_bytes()).await;
                                            let _ = stream.flush().await;
                                            tracing::error!("[oauth] Token exchange failed: {}", err_msg);
                                            break;
                                        }
                                    }
                                }
                            }

                            let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(not_found.as_bytes()).await;
                            let _ = stream.flush().await;
                        }
                    }
                }
            }
        }
        task_listeners.write().remove(&port);
    });
    listeners.write().insert(port, handle.abort_handle());
}
