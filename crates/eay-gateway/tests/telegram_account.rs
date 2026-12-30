//! The Telegram account feature against a fake account: no test here reaches Telegram.

#![allow(clippy::unwrap_used)]

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    routing::post,
    Json, Router,
};
use eay_gateway::core::telegram_account::{
    App, Chat, Connection, Connector, Folder, Fut, Kind, SavedLogin, SignIn, TelegramAccount, TgError,
};
use eay_gateway::core::{GatewayEngine, GatewayStore};
use eay_gateway::gateway_router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const HASH: &str = "0123456789abcdef0123456789abcdef";
const KEY: &str = "auth-key-of-the-fake-account";
const URI: &str = "/gateway/integrations/telegram-account";

#[derive(Default)]
struct World {
    chats: Vec<Chat>,
    folders: Vec<Folder>,
    /// Chats that were left or deleted, in order.
    removed: Vec<String>,
    /// Answers for the next `remove` calls, before they work.
    errors: Vec<TgError>,
    two_step: bool,
    signed_out: bool,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

impl Connector for Fake {
    fn open(&self, _: &App, _: Option<&SavedLogin>) -> Result<Arc<dyn Connection>, TgError> {
        Ok(Arc::new(self.clone()))
    }
}

impl Fake {
    fn now<T: Send + 'static>(&self, f: impl FnOnce(&mut World) -> Result<T, TgError>) -> Fut<'static, T> {
        let result = f(&mut self.0.lock().unwrap());
        Box::pin(async move { result })
    }
}

impl Connection for Fake {
    fn request_code<'a>(&'a self, _: &'a str) -> Fut<'a, ()> {
        self.now(|_| Ok(()))
    }
    fn sign_in<'a>(&'a self, code: &'a str) -> Fut<'a, SignIn> {
        self.now(|w| match code {
            "12345" if w.two_step => Ok(SignIn::Password { hint: Some("first pet".into()) }),
            "12345" => Ok(SignIn::Done { name: "Test User".into() }),
            _ => Err(TgError::Other("This code is wrong or expired.".into())),
        })
    }
    fn check_password<'a>(&'a self, password: &'a str) -> Fut<'a, SignIn> {
        self.now(|_| match password {
            "correct" => Ok(SignIn::Done { name: "Test User".into() }),
            _ => Err(TgError::Other("This password is wrong.".into())),
        })
    }
    fn saved_login(&self) -> Option<SavedLogin> {
        Some(SavedLogin { dc: 4, key: KEY.into() })
    }
    fn sign_out(&self) -> Fut<'_, ()> {
        self.now(|w| {
            w.signed_out = true;
            Ok(())
        })
    }
    fn chats(&self) -> Fut<'_, Vec<Chat>> {
        self.now(|w| Ok(w.chats.clone()))
    }
    fn folders(&self) -> Fut<'_, Vec<Folder>> {
        self.now(|w| Ok(w.folders.clone()))
    }
    fn remove<'a>(&'a self, chat: &'a Chat) -> Fut<'a, ()> {
        self.now(|w| {
            if !w.errors.is_empty() {
                return Err(w.errors.remove(0));
            }
            w.chats.retain(|c| c.id != chat.id);
            w.removed.push(chat.id.clone());
            Ok(())
        })
    }
    fn edit_folder<'a>(&'a self, id: Option<i32>, name: &'a str, add: &'a [Chat], remove: &'a [Chat]) -> Fut<'a, ()> {
        self.now(|w| {
            let id = id.unwrap_or_else(|| {
                let id = 2 + w.folders.len() as i32;
                w.folders.push(Folder { id, name: name.into(), chats: Vec::new() });
                id
            });
            let folder = w.folders.iter_mut().find(|f| f.id == id).unwrap();
            folder.chats.extend(add.iter().map(|c| c.id.clone()));
            folder.chats.retain(|id| !remove.iter().any(|c| c.id == *id));
            Ok(())
        })
    }
    fn delete_folder(&self, id: i32) -> Fut<'_, ()> {
        self.now(|w| {
            w.folders.retain(|f| f.id != id);
            Ok(())
        })
    }
}

fn chat(id: &str, name: &str, kind: Kind, owner: bool) -> Chat {
    Chat {
        id: id.into(),
        name: name.into(),
        kind,
        last_active: Some(1_700_000_000),
        owner,
        archived: false,
        folders: Vec::new(),
        peer: id.chars().next().unwrap(),
        number: id[1..].parse().unwrap(),
        access_hash: 987_654_321,
    }
}

struct Gw {
    app: Router,
    engine: GatewayEngine,
    fake: Fake,
    dir: tempfile::TempDir,
}

fn gateway(pace: Duration) -> Gw {
    let fake = Fake::default();
    fake.0.lock().unwrap().chats = vec![
        chat("c1", "Slot Gacor", Kind::Channel, false),
        chat("g2", "Slot Maxwin", Kind::Group, false),
        chat("u3", "Budi", Kind::Private, false),
        chat("c4", "My own group", Kind::Group, true),
    ];
    let dir = tempfile::tempdir().unwrap();
    let mut engine = GatewayEngine::new(GatewayStore::new(dir.path()).unwrap());
    engine.telegram = TelegramAccount::with_connector(Box::new(fake.clone()), pace);
    Gw { app: gateway_router(engine.clone()), engine, fake, dir }
}

impl Gw {
    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        send(&self.app, method, &format!("{URI}{path}"), body).await
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, body) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}: {body}");
        body
    }

    async fn error(&self, method: &str, path: &str, body: Value) -> String {
        let (status, body) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {path}: {body}");
        body["error"]["message"].as_str().unwrap().to_string()
    }

    async fn signed_in(self) -> Self {
        self.ok("POST", "/login", login()).await;
        self.ok("POST", "/login/code", json!({ "code": "12345" })).await;
        self.ok("GET", "/chats", Value::Null).await;
        self
    }

    /// The clean-up once it has ended.
    async fn finished(&self) -> Value {
        for _ in 0..200 {
            let job = self.ok("GET", "", Value::Null).await["job"].clone();
            if job["running"] == false {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the clean-up never ended");
    }

    fn removed(&self) -> Vec<String> {
        self.fake.0.lock().unwrap().removed.clone()
    }
}

async fn send(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri).header("content-type", "application/json").header("x-eay-session-id", "tg-test");
    let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn login() -> Value {
    json!({ "api_id": 4242, "api_hash": HASH, "phone": "+62 812-3456-789" })
}

#[tokio::test]
async fn signs_in_with_a_code_and_a_two_step_password() {
    let gw = gateway(Duration::ZERO);
    gw.fake.0.lock().unwrap().two_step = true;

    assert!(gw
        .error("POST", "/login", json!({ "api_id": 4242, "api_hash": "short", "phone": "+628123456789" }))
        .await
        .contains("API hash"));
    assert!(gw.error("POST", "/login", json!({ "api_id": 4242, "api_hash": HASH, "phone": "08123456789" })).await.contains("country code"));
    assert!(gw.error("POST", "/login/code", json!({ "code": "12345" })).await.contains("Start again"));

    assert_eq!(gw.ok("POST", "/login", login()).await["login_step"], "code");
    assert!(
        gw.error("POST", "/login/password", json!({ "password": "correct" })).await.contains("Start again"),
        "no password was asked yet"
    );
    // A wrong code or password keeps the sign-in open for another try.
    assert!(gw.error("POST", "/login/code", json!({ "code": "00000" })).await.contains("wrong or expired"));
    let step = gw.ok("POST", "/login/code", json!({ "code": "123 45" })).await;
    assert_eq!((step["login_step"].as_str(), step["password_hint"].as_str()), (Some("password"), Some("first pet")));
    assert!(gw.error("POST", "/login/password", json!({ "password": "nope" })).await.contains("password is wrong"));
    let done = gw.ok("POST", "/login/password", json!({ "password": "correct" })).await;
    assert_eq!(done, json!({ "connected": true, "name": "Test User", "login_step": null, "password_hint": null, "job": null }));
    assert!(gw.error("POST", "/login", login()).await.contains("already connected"));
}

#[tokio::test]
async fn the_login_is_encrypted_on_disk_and_never_returned() {
    let gw = gateway(Duration::ZERO).signed_in().await;
    let shown = format!("{}{}", gw.ok("GET", "", Value::Null).await, gw.ok("GET", "/chats", Value::Null).await);
    for secret in [KEY, HASH, "987654321", "3456789"] {
        assert!(!shown.contains(secret), "{secret} is in {shown}");
        for file in std::fs::read_dir(gw.dir.path()).unwrap().flatten().filter(|f| f.path().is_file()) {
            let bytes = std::fs::read(file.path()).unwrap();
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "{secret} is in {:?}", file.path());
        }
    }
    assert_eq!(gw.ok("DELETE", "", Value::Null).await["warning"], Value::Null);
    assert!(gw.fake.0.lock().unwrap().signed_out);
    assert_eq!(gw.ok("GET", "", Value::Null).await["connected"], false);
    assert!(gw.error("GET", "/chats", Value::Null).await.contains("No Telegram account"));
}

#[tokio::test]
async fn a_cancelled_sign_in_cannot_be_finished() {
    let gw = gateway(Duration::ZERO);
    gw.ok("POST", "/login", login()).await;
    assert_eq!(gw.ok("DELETE", "/login", Value::Null).await["login_step"], Value::Null);
    gw.error("POST", "/login/code", json!({ "code": "12345" })).await;
    assert_eq!(gw.ok("GET", "", Value::Null).await["connected"], false);
}

#[tokio::test]
async fn a_clean_up_removes_the_chosen_chats_and_keeps_owned_ones() {
    let gw = gateway(Duration::ZERO).signed_in().await;
    assert!(gw.error("POST", "/cleanup", json!({ "chat_ids": [] })).await.contains("at least one"));
    assert!(gw.error("POST", "/cleanup", json!({ "chat_ids": ["c1", "c999"] })).await.contains("not in the list"));
    assert!(gw.removed().is_empty(), "an unknown id removes nothing");

    gw.ok("POST", "/cleanup", json!({ "chat_ids": ["c1", "c4", "u3", "c1"] })).await;
    let job = gw.finished().await;
    assert_eq!((job["total"].as_i64(), job["removed"].as_i64()), (Some(2), Some(2)));
    assert_eq!(job["skipped"][0]["name"], "My own group");
    assert_eq!(gw.removed(), ["c1", "u3"]);
    let left = gw.ok("GET", "/chats", Value::Null).await;
    assert_eq!(left["chats"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect::<Vec<_>>(), ["g2", "c4"]);
}

#[tokio::test]
async fn a_clean_up_waits_when_told_to_and_goes_on_after_a_refusal() {
    let gw = gateway(Duration::ZERO).signed_in().await;
    gw.fake.0.lock().unwrap().errors = vec![TgError::Wait(1), TgError::Other("Telegram refused this.".into())];
    gw.ok("POST", "/cleanup", json!({ "chat_ids": ["c1", "g2"] })).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let job = gw.ok("GET", "", Value::Null).await["job"].clone();
    assert!(job["waiting_until"].is_i64() && gw.removed().is_empty(), "{job}");
    let job = gw.finished().await;
    assert_eq!(job["failed"], json!([{ "id": "c1", "name": "Slot Gacor", "reason": "Telegram refused this." }]));
    assert_eq!((job["waiting_until"].clone(), gw.removed()), (Value::Null, vec!["g2".to_string()]));
}

#[tokio::test]
async fn a_clean_up_can_be_stopped_and_only_one_runs() {
    let gw = gateway(Duration::from_secs(60)).signed_in().await;
    gw.ok("POST", "/cleanup", json!({ "chat_ids": ["c1", "g2", "u3"] })).await;
    assert!(gw.error("POST", "/cleanup", json!({ "chat_ids": ["u3"] })).await.contains("already running"));
    gw.ok("DELETE", "/cleanup", Value::Null).await;
    let job = gw.finished().await;
    assert_eq!((job["removed"].as_i64(), job["stopped"].as_str()), (Some(1), Some("Stopped by you.")));
    assert_eq!(gw.removed(), ["c1"]);
    // The stop does not reach the next clean-up.
    gw.ok("POST", "/cleanup", json!({ "chat_ids": ["u3"] })).await;
    assert_eq!(gw.finished().await["stopped"], Value::Null);
}

#[tokio::test]
async fn long_waits_and_an_ended_session_stop_the_clean_up() {
    let gw = gateway(Duration::ZERO).signed_in().await;
    gw.fake.0.lock().unwrap().errors = vec![TgError::Wait(86_400)];
    gw.ok("POST", "/cleanup", json!({ "chat_ids": ["c1", "g2"] })).await;
    assert!(gw.finished().await["stopped"].as_str().unwrap().contains("wait 1440 minutes"));

    gw.fake.0.lock().unwrap().errors = vec![TgError::SignedOut];
    gw.ok("POST", "/cleanup", json!({ "chat_ids": ["c1", "g2"] })).await;
    assert!(gw.finished().await["stopped"].as_str().unwrap().contains("Sign in again"));
    assert!(gw.removed().is_empty());
    assert_eq!(gw.ok("GET", "", Value::Null).await["connected"], false);
}

#[tokio::test]
async fn folders_are_made_changed_and_deleted() {
    let gw = gateway(Duration::ZERO).signed_in().await;
    assert!(gw.error("POST", "/folders", json!({ "name": "A name that is too long", "add": ["c1"] })).await.contains("12 characters"));
    let list = gw.ok("POST", "/folders", json!({ "name": "Slots", "add": ["c1", "g2"] })).await;
    let id = list["folders"][0]["id"].clone();
    assert_eq!(list["chats"][0]["folders"], json!([id]));
    // The same name means the same folder.
    let list = gw.ok("POST", "/folders", json!({ "name": "slots", "add": ["u3"], "remove": ["c1"] })).await;
    assert_eq!(list["folders"].as_array().unwrap().len(), 1);
    assert_eq!((list["chats"][0]["folders"].clone(), list["chats"][2]["folders"].clone()), (json!([]), json!([id])));
    let list = gw.ok("DELETE", &format!("/folders/{id}"), Value::Null).await;
    assert_eq!((list["folders"].clone(), list["chats"].as_array().unwrap().len()), (json!([]), 4));
}

/// A model that asks for one tool call, taken from the user's text, and then repeats the result.
async fn model(State(seen): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>) -> Sse {
    seen.lock().unwrap().push(body.clone());
    let messages = body["messages"].as_array().unwrap();
    let delta = match messages.iter().rev().find(|m| m["role"] == "tool") {
        Some(m) => json!({ "role": "assistant", "content": m["content"] }),
        None => {
            let text = messages.iter().rev().find(|m| m["role"] == "user").unwrap()["content"].as_str().unwrap();
            let call = text.split_once("CALL ").and_then(|(_, c)| c.split_once(' '));
            let Some((tool, args)) = call else { return reply(json!({ "role": "assistant", "content": "hi" }), "stop") };
            json!({ "role": "assistant", "tool_calls": [{ "index": 0, "id": "call_t", "type": "function",
                "function": { "name": format!("mcp__eay_telegram__{tool}"), "arguments": args } }] })
        }
    };
    let finish = if delta["tool_calls"].is_null() { "stop" } else { "tool_calls" };
    reply(delta, finish)
}

type Sse = ([(&'static str, &'static str); 1], String);

fn reply(delta: Value, finish: &str) -> Sse {
    let chunk = json!({ "id": "c", "object": "chat.completion.chunk", "created": 1, "model": "mock-model",
        "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] });
    ([("content-type", "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n"))
}

async fn with_model(gw: &Gw) -> Arc<Mutex<Vec<Value>>> {
    let seen: Arc<Mutex<Vec<Value>>> = Default::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new().route("/v1/chat/completions", post(model)).with_state(seen.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    gw.engine.store.connect_provider("deepseek", "sk-test", Some(&url)).unwrap();
    gw.engine.store.set_provider_models("deepseek", &["mock-model".to_string()]).unwrap();
    seen
}

impl Gw {
    /// Sends one chat message; answers the approval, if one appears, with `approve`.
    async fn ask(&self, text: &str, approve: bool) -> (String, Option<Value>) {
        let app = self.app.clone();
        let body = json!({ "model": "deepseek/mock-model", "messages": [{ "role": "user", "content": text }] });
        let chat = tokio::spawn(async move { send(&app, "POST", "/v1/chat/completions", body).await });
        let mut asked = None;
        while !chat.is_finished() {
            let (_, list) = send(&self.app, "GET", "/gateway/approvals", Value::Null).await;
            if let Some(a) = list["approvals"].as_array().and_then(|a| a.first()).filter(|_| asked.is_none()) {
                assert!(self.removed().is_empty(), "nothing happens before the approval");
                asked = Some(a["arguments"].clone());
                send(&self.app, "POST", &format!("/gateway/approvals/{}", a["id"].as_str().unwrap()), json!({ "approve": approve })).await;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, body) = chat.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        (body["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string(), asked)
    }
}

#[tokio::test]
async fn an_agent_needs_approval_of_the_real_names_for_every_change() {
    let gw = gateway(Duration::ZERO).signed_in().await;
    with_model(&gw).await;

    let (list, asked) = gw.ask("telegram CALL telegram_list_chats {\"query\":\"slot, budi\"}", true).await;
    assert!(asked.is_none(), "reading the list does not ask");
    assert!(
        list.contains("c1 | Slot Gacor | channel | 2023-11-14") && list.contains("u3 | Budi") && !list.contains("My own group"),
        "{list}"
    );

    let call = "telegram CALL telegram_remove_chats {\"chat_ids\":[\"c1\",\"u3\",\"c4\"]}";
    let (said, asked) = gw.ask(call, false).await;
    let names = json!({ "chats_to_remove": 2, "leave": ["Slot Gacor"], "delete": ["Budi"], "kept_because_you_own_them": ["My own group"] });
    assert_eq!(asked, Some(names));
    assert!(said.contains("did not approve") && gw.removed().is_empty(), "{said}");

    let (said, asked) = gw.ask("telegram CALL telegram_remove_chats {\"chat_ids\":[\"c1\",\"c999\"]}", true).await;
    assert!(asked.is_none() && said.contains("not in the list"), "{said}");

    let (_, asked) = gw.ask("telegram CALL telegram_edit_folder {\"folder\":\"Slots\",\"add\":[\"c1\"]}", true).await;
    assert_eq!(asked, Some(json!({ "folder": "Slots", "new_folder": true, "add": ["Slot Gacor"], "remove": [] })));
    assert_eq!(gw.fake.0.lock().unwrap().folders[0].chats, ["c1"]);

    assert!(gw.ask(call, true).await.0.starts_with("Started: 2 chats"));
    gw.finished().await;
    assert_eq!(gw.removed(), ["c1", "u3"]);
}

#[tokio::test]
async fn the_tools_are_offered_only_when_signed_in_and_asked_for() {
    let offered = |seen: &Arc<Mutex<Vec<Value>>>| seen.lock().unwrap().last().unwrap()["tools"].to_string().contains("eay_telegram");
    let gw = gateway(Duration::ZERO);
    let seen = with_model(&gw).await;
    gw.ask("clean up telegram", true).await;
    assert!(!offered(&seen));
    let gw = gw.signed_in().await;
    gw.ask("group the rows by channel", true).await;
    assert!(!offered(&seen));
    gw.ask("bersihkan grup slot", true).await;
    assert!(offered(&seen));
}
