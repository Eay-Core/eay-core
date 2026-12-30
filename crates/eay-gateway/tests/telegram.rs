//! The Telegram bot against a fake Telegram server and a fake model, both on local ports.
//! One test, because the server's address comes from an environment variable of the whole process.

#![allow(clippy::unwrap_used)]

mod fake_account;

use axum::{
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use eay_gateway::core::telegram_account::{Kind, TelegramAccount};
use eay_gateway::core::{GatewayEngine, GatewayStore};
use eay_gateway::gateway_router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const TOKEN: &str = "123456:TEST-token_abc";
const ME: i64 = 7;
const STRANGER: i64 = 666;

#[derive(Default)]
struct Fake {
    /// Updates not fetched yet, with their id.
    updates: Vec<Value>,
    next_update: i64,
    /// Every call except getUpdates and typing, oldest first.
    calls: Vec<(String, Value)>,
    webhook: String,
    /// What the model was asked, newest last.
    asked: Vec<Value>,
}
type Shared = Arc<Mutex<Fake>>;

async fn telegram(State(fake): State<Shared>, Path((bot, method)): Path<(String, String)>, Json(body): Json<Value>) -> Response {
    if bot != format!("bot{TOKEN}") {
        let error = json!({ "ok": false, "error_code": 401, "description": "Unauthorized" });
        return (StatusCode::UNAUTHORIZED, Json(error)).into_response();
    }
    let result = match method.as_str() {
        "getMe" => json!({ "id": 123456, "username": "my_eay_bot" }),
        "getWebhookInfo" => json!({ "url": fake.lock().unwrap().webhook }),
        "getUpdates" => {
            let offset = body["offset"].as_i64().unwrap();
            for _ in 0..20 {
                let waiting = {
                    let mut f = fake.lock().unwrap();
                    f.updates.retain(|u| u["update_id"].as_i64().unwrap() >= offset);
                    f.updates.clone()
                };
                if !waiting.is_empty() {
                    return Json(json!({ "ok": true, "result": waiting })).into_response();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            json!([])
        }
        "sendChatAction" => json!(true),
        _ => {
            fake.lock().unwrap().calls.push((method, body));
            json!(true)
        }
    };
    Json(json!({ "ok": true, "result": result })).into_response()
}

/// "WRITE <file>" calls the project's write tool, "telegram remove <ids>" the account clean-up, "ASK" the question tool, "HANG" never answers.
async fn model(State(fake): State<Shared>, Json(body): Json<Value>) -> Response {
    fake.lock().unwrap().asked.push(body.clone());
    let messages = body["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let said = last["content"].as_str().unwrap_or("");
    let call = |name: &str, args: Value| {
        json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_1", "type": "function",
            "function": { "name": name, "arguments": args.to_string() } }] })
    };
    let delta = if last["role"] == "tool" {
        json!({ "role": "assistant", "content": format!("tool said: {said}") })
    } else if let Some(file) = said.strip_prefix("WRITE ") {
        call("mcp__eay_project__write_file", json!({ "path": file, "content": "hi" }))
    } else if let Some(ids) = said.strip_prefix("telegram remove ") {
        call("mcp__eay_telegram__telegram_remove_chats", json!({ "chat_ids": ids.split(',').collect::<Vec<_>>() }))
    } else if said == "ASK" {
        call("eay_ask_user", json!({ "questions": [{ "question": "Which color?", "options": ["red", "blue"] }] }))
    } else {
        if said == "HANG" {
            std::future::pending::<()>().await;
        }
        json!({ "role": "assistant", "content": "pong" })
    };
    let finish = if delta["tool_calls"].is_array() { "tool_calls" } else { "stop" };
    if body["stream"] == true {
        let chunk = json!({ "id": "c", "object": "chat.completion.chunk", "model": "mock-model",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] });
        return ([("content-type", "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n")).into_response();
    }
    Json(json!({ "id": "c", "object": "chat.completion", "model": "mock-model",
        "choices": [{ "index": 0, "message": delta, "finish_reason": finish }] }))
    .into_response()
}

struct World {
    app: Router,
    engine: GatewayEngine,
    fake: Shared,
    seen: usize,
}

impl World {
    async fn call(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
        let resp = self.app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn update(&self, mut update: Value) {
        let mut f = self.fake.lock().unwrap();
        f.next_update += 1;
        update["update_id"] = json!(f.next_update);
        f.updates.push(update);
    }

    fn write(&self, from: i64, text: &str) {
        self.update(json!({ "message": { "message_id": 1, "text": text,
            "from": { "id": from, "first_name": "Ana" }, "chat": { "id": from, "type": "private" } } }));
    }

    fn press(&self, from: i64, data: &str) {
        self.update(json!({ "callback_query": { "id": "cb", "data": data, "from": { "id": from },
            "message": { "message_id": 9, "text": "the question", "chat": { "id": from, "type": "private" } } } }));
    }

    /// The next message or edit the bot sends; fails when none comes.
    async fn next(&mut self) -> Value {
        for _ in 0..400 {
            let calls = self.fake.lock().unwrap().calls.clone();
            while let Some((method, body)) = calls.get(self.seen) {
                self.seen += 1;
                if matches!(method.as_str(), "sendMessage" | "editMessageText") {
                    assert_eq!(body["chat_id"], ME, "only the linked chat hears anything: {body}");
                    assert_eq!(body["link_preview_options"]["is_disabled"], true);
                    return body.clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the bot sent nothing");
    }

    async fn next_text(&mut self) -> String {
        self.next().await["text"].as_str().unwrap().to_string()
    }

    /// Waits until the bot has fetched everything, then checks that it stayed silent.
    async fn silent(&self) {
        for _ in 0..250 {
            if self.fake.lock().unwrap().updates.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let f = self.fake.lock().unwrap();
        assert!(f.updates.is_empty(), "not fetched: {:?}", f.updates);
        let new: Vec<_> = f.calls[self.seen..].iter().filter(|(m, _)| m == "sendMessage" || m == "editMessageText").collect();
        assert!(new.is_empty(), "{new:?}");
    }
}

/// The data of the button at `i` in the first row.
fn button(message: &Value, i: usize) -> String {
    message["reply_markup"]["inline_keyboard"][0][i]["callback_data"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn the_bot_serves_only_its_owner_and_asks_before_changes() {
    let fake: Shared = Default::default();
    let servers = Router::new()
        .route("/v1/chat/completions", post(model))
        .route("/v1/models", get(|| async { Json(json!({ "data": [{ "id": "mock-model" }] })) }))
        .route("/:bot/:method", post(telegram))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, servers).await.unwrap() });
    std::env::set_var("EAY_TELEGRAM_API_BASE", &base);

    let dir = tempfile::tempdir().unwrap();
    let mut engine = GatewayEngine::new(GatewayStore::new(dir.path()).unwrap());
    let account = fake_account::Fake::default();
    account.0.lock().unwrap().chats = vec![
        fake_account::chat("c1", "Slot Gacor", Kind::Channel, false),
        fake_account::chat("u3", "Budi", Kind::Private, false),
        fake_account::chat("c4", "My own group", Kind::Group, true),
    ];
    engine.telegram = TelegramAccount::with_connector(Box::new(account.clone()), Duration::ZERO);
    engine.store.connect_provider("deepseek", "sk-test", Some(&format!("{base}/v1"))).unwrap();
    engine.store.set_provider_models("deepseek", &["mock-model".to_string()]).unwrap();
    engine.store.set_setting("provider_priority", &json!(["deepseek"]).to_string()).unwrap();
    let mut w = World { app: gateway_router(engine.clone()), engine: engine.clone(), fake: fake.clone(), seen: 0 };
    tokio::spawn(eay_gateway::telegram::run(engine));

    // Connecting: a wrong token and a bot that serves something else are refused, without leaking the token.
    let url = "/gateway/integrations/telegram";
    for bad in ["", "hello", "123:../../x", "123456:WRONG"] {
        let (st, body) = w.call("POST", &format!("{url}/connect"), json!({ "token": bad })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
        assert!(!body.to_string().contains("WRONG"), "{body}");
    }
    fake.lock().unwrap().webhook = "https://other.example/hook".into();
    let (st, body) = w.call("POST", &format!("{url}/connect"), json!({ "token": TOKEN })).await;
    assert!(st == StatusCode::BAD_REQUEST && body.to_string().contains("another service"), "{body}");
    assert_eq!(w.call("GET", url, json!(null)).await.1["connected"], false);
    fake.lock().unwrap().webhook.clear();
    let (st, body) = w.call("POST", &format!("{url}/connect"), json!({ "token": TOKEN })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(!body.to_string().contains("TEST-token"));
    let link = body["pair_link"].as_str().unwrap().to_string();
    let code = link.strip_prefix("https://t.me/my_eay_bot?start=").unwrap().to_string();
    let stored = w.engine.store.get_setting("telegram_integration").unwrap();
    assert!(!stored.contains("TEST-token") && !stored.contains(&code), "stored in plain text");

    // Linking: only the code works, only once, and the status never shows the code.
    w.write(STRANGER, "/start");
    w.write(STRANGER, "/start wrong");
    w.write(STRANGER, "hello");
    w.silent().await;
    w.write(ME, &format!("/start {code}"));
    assert!(w.next_text().await.starts_with("Connected."));
    w.write(STRANGER, &format!("/start {code}"));
    w.write(STRANGER, "hello");
    w.silent().await;
    let status = w.call("GET", url, json!(null)).await.1;
    assert_eq!((&status["linked"], &status["linked_name"]), (&json!(true), &json!("Ana")));
    assert_eq!(status["pairing"], false);
    assert!(status["error"].is_null() && !status.to_string().contains(&code), "{status}");

    // Chat, with memory; /new forgets it.
    w.write(ME, "/agents");
    let menu = w.next().await;
    assert_eq!(button(&menu, 0), "g:");
    w.press(ME, "g:");
    assert!(w.next_text().await.contains("automatic model"));
    w.write(ME, "first message");
    assert_eq!(w.next_text().await, "pong");
    w.write(ME, "second message");
    assert_eq!(w.next_text().await, "pong");
    assert!(fake.lock().unwrap().asked.last().unwrap()["messages"].to_string().contains("first message"));
    w.write(ME, "/new");
    assert!(w.next_text().await.starts_with("New conversation"));
    w.write(ME, "third message");
    assert_eq!(w.next_text().await, "pong");
    assert!(!fake.lock().unwrap().asked.last().unwrap()["messages"].to_string().contains("first message"));

    // Writing a file waits for the button; a stranger cannot press it.
    let root = tempfile::tempdir().unwrap();
    let project = json!({ "name": "shop", "root": root.path() });
    let project = w.call("POST", "/gateway/projects", project).await.1["project"]["id"].as_str().unwrap().to_string();
    w.press(ME, &format!("p:{project}"));
    assert!(w.next_text().await.contains("Project: shop"));
    for (file, approve) in [("no.txt", false), ("yes.txt", true)] {
        w.write(ME, &format!("WRITE {file}"));
        let ask = w.next().await;
        assert!(ask["text"].as_str().unwrap().contains(file), "{ask}");
        let data = button(&ask, usize::from(!approve));
        w.press(STRANGER, &button(&ask, 0));
        w.silent().await;
        assert!(!root.path().join(file).exists());
        w.press(ME, &data);
        let (a, b) = (w.next_text().await, w.next_text().await);
        let (edit, answer) = if a.starts_with("the question") { (a, b) } else { (b, a) };
        assert!(edit.contains(if approve { "Approved" } else { "Denied" }), "{edit}");
        assert!(answer.starts_with("tool said"), "{answer}");
        assert_eq!(root.path().join(file).exists(), approve);
        w.press(ME, &data);
        assert!(w.next_text().await.contains("Already answered"));
    }

    // Cleaning up the user's own account from the phone: the button is under the real names.
    let own = "/gateway/integrations/telegram-account";
    let login = json!({ "api_id": 4242, "api_hash": "0123456789abcdef0123456789abcdef", "phone": "+628123456789" });
    assert_eq!(w.call("POST", &format!("{own}/login"), login).await.0, StatusCode::OK);
    assert_eq!(w.call("POST", &format!("{own}/login/code"), json!({ "code": "12345" })).await.0, StatusCode::OK);
    assert_eq!(w.call("GET", &format!("{own}/chats"), json!(null)).await.0, StatusCode::OK);
    for approve in [false, true] {
        w.write(ME, "telegram remove c1,u3,c4");
        let ask = w.next().await;
        let text = ask["text"].as_str().unwrap();
        for shown in ["\"chats_to_remove\": 2", "Slot Gacor", "Budi", "kept_because_you_own_them", "My own group"] {
            assert!(text.contains(shown), "{shown} is missing: {text}");
        }
        assert!(account.0.lock().unwrap().removed.is_empty());
        w.press(ME, &button(&ask, usize::from(!approve)));
        let (a, b) = (w.next_text().await, w.next_text().await);
        let answer = if a.starts_with("the question") { b } else { a };
        assert!(answer.contains(if approve { "Started: 2 chats" } else { "did not approve" }), "{answer}");
    }
    for _ in 0..100 {
        if account.0.lock().unwrap().removed.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(account.0.lock().unwrap().removed, ["c1", "u3"]);

    // A question is answered with the next message.
    w.write(ME, "ASK");
    let question = w.next_text().await;
    assert!(question.contains("Which color?") && question.contains("blue"), "{question}");
    w.write(ME, "blue please");
    assert!(w.next_text().await.contains("blue please"));

    // One answer at a time, and /stop ends it.
    w.write(ME, "HANG");
    w.write(ME, "are you there?");
    assert!(w.next_text().await.starts_with("Still working"));
    w.write(ME, "/stop");
    assert_eq!(w.next_text().await, "Stopped.");
    w.write(ME, "/stop");
    assert_eq!(w.next_text().await, "Nothing is running.");

    // A finished ticket can be sent back with feedback, then approved, once.
    let tasks = format!("/gateway/projects/{project}/tasks");
    let ticket = w.call("POST", &tasks, json!({ "title": "Add a cart", "status": "ready" })).await.1;
    let id = ticket["task"]["id"].as_str().or(ticket["id"].as_str()).unwrap_or_else(|| panic!("{ticket}")).to_string();
    let (st, body) = w.call("POST", &format!("{tasks}/{id}/run"), json!({ "model_override": "auto" })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let done = w.next().await;
    let text = done["text"].as_str().unwrap();
    assert!(text.contains("ready for review") && text.contains("Add a cart") && text.contains("pong"), "{text}");
    w.press(ME, &button(&done, 1));
    assert!(w.next_text().await.starts_with("What should change"));
    w.write(ME, "Make it blue");
    assert!(w.next_text().await.contains("is being changed"));
    let done = w.next().await;
    assert!(done["text"].as_str().unwrap().contains("ready for review"), "{done}");
    assert!(fake.lock().unwrap().asked.last().unwrap()["messages"].to_string().contains("Make it blue"));
    w.press(ME, &button(&done, 0));
    w.press(ME, &button(&done, 0));
    assert!(w.next_text().await.contains("approved"));
    assert!(w.next_text().await.contains("not waiting for review"));
    assert_eq!(w.engine.store.get_task_detail(&project, &id).unwrap().unwrap().task.status, "done");

    // With notifications off, tickets stay quiet.
    assert_eq!(w.call("PATCH", url, json!({ "notify": false })).await.1["notify"], false);
    let quiet = w.call("POST", &tasks, json!({ "title": "Quiet", "status": "ready" })).await.1;
    let id = quiet["task"]["id"].as_str().or(quiet["id"].as_str()).unwrap().to_string();
    w.call("POST", &format!("{tasks}/{id}/run"), json!({ "model_override": "auto" })).await;
    w.silent().await;

    // A new link moves the bot to whoever uses it; until then the old account keeps working.
    let link = w.call("POST", &format!("{url}/pair"), json!({})).await.1["pair_link"].as_str().unwrap().to_string();
    assert!(!link.contains(&code));
    w.write(ME, "/stop");
    assert_eq!(w.next_text().await, "Nothing is running.");

    // Disconnected: nothing is answered and the token is gone.
    assert_eq!(w.call("DELETE", url, json!(null)).await.1["connected"], false);
    assert_eq!(w.engine.store.get_setting("telegram_integration").as_deref(), Some(""));
    assert_eq!(w.call("POST", &format!("{url}/pair"), json!({})).await.0, StatusCode::BAD_REQUEST);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    w.write(ME, "hello");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fake.lock().unwrap().updates.len(), 1, "a disconnected bot fetches nothing");
}
