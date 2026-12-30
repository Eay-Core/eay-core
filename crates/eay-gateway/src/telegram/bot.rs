//! The running bot: reads messages, runs chats and reports what needs the user's attention.

use super::api::Api;
use super::{load, new_id, update, Config, ERROR_KEY, OFFSET_KEY};
use crate::routes::tasks;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use eay_gateway_core::engine::{ActivityEvent, ChatOptions, ChatReply, GatewayEngine, PendingApproval};
use eay_gateway_core::mcp::ToolPolicy;
use eay_gateway_core::store::ProjectTaskDetail;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

pub(super) const COMMANDS: [(&str, &str); 5] = [
    ("projects", "Choose the project to work in"),
    ("agents", "Choose who answers"),
    ("new", "Start a new conversation"),
    ("stop", "Stop the running answer"),
    ("help", "What this bot can do"),
];

/// How often a waiting bot looks whether its settings changed.
const CHECK_EVERY: Duration = Duration::from_secs(2);
const POLL_SECS: u64 = 25;
const MAX_BACKOFF_SECS: u64 = 60;
/// Telegram allows 4096 UTF-16 units per message; the rest is room for what gets added to it.
const MESSAGE_UNITS: usize = 3900;
const DETAIL_UNITS: usize = 3000;
/// Telegram allows 100 buttons under one message, each with at most 64 bytes of data.
const MAX_BUTTONS: usize = 90;
const MAX_BUTTON_DATA: usize = 64;

struct Bot {
    engine: GatewayEngine,
    state: Mutex<BotState>,
}

#[derive(Default)]
struct BotState {
    /// The chat that is being answered now.
    run: Option<(String, tokio::task::AbortHandle)>,
    /// Approvals and questions already sent, so each is sent once.
    sent: HashSet<String>,
    /// Ticket (project, task) the next message is review feedback for.
    feedback: Option<(String, String)>,
}

type Buttons = Vec<Vec<Value>>;

fn button(text: &str, data: String) -> Value {
    json!({ "text": text, "callback_data": data })
}

/// Runs for as long as the gateway does; waits while no bot is connected.
pub async fn run(engine: GatewayEngine) {
    let bot = Arc::new(Bot { engine, state: Mutex::default() });
    tokio::spawn(bot.clone().report());
    let mut backoff = 2;
    loop {
        let Some(cfg) = load(&bot.engine.store) else {
            bot.stop_run();
            tokio::time::sleep(CHECK_EVERY).await;
            continue;
        };
        let api = bot.api(&cfg);
        let ask = json!({ "offset": bot.offset(&cfg), "timeout": POLL_SECS, "allowed_updates": ["message", "callback_query"] });
        let reply = tokio::select! {
            r = api.once("getUpdates", &ask, Duration::from_secs(POLL_SECS + 15)) => r,
            () = bot.token_changed(&cfg.token) => {
                bot.stop_run();
                continue;
            }
        };
        match reply {
            Ok(updates) => {
                backoff = 2;
                bot.set_error("");
                for update in updates.as_array().into_iter().flatten() {
                    // Saved first: a message that crashes the gateway must not come back after a restart.
                    if let Some(id) = update["update_id"].as_i64() {
                        bot.save_offset(&cfg, id + 1);
                    }
                    bot.handle(&cfg.token, update).await;
                }
            }
            Err(e) => {
                tracing::warn!("[telegram] {}", e.message);
                bot.set_error(&e.message);
                let wait = e.retry_after.unwrap_or(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF_SECS);
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(wait)) => {},
                    () = bot.token_changed(&cfg.token) => {},
                }
            }
        }
    }
}

impl Bot {
    fn state(&self) -> MutexGuard<'_, BotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn api(&self, cfg: &Config) -> Api {
        Api::new(self.engine.http_client.clone(), &cfg.token)
    }

    async fn token_changed(&self, token: &str) {
        while load(&self.engine.store).is_some_and(|c| c.token == token) {
            tokio::time::sleep(CHECK_EVERY).await;
        }
    }

    /// Update ids belong to one bot, so the bot's id (the start of its token) is stored with them.
    fn offset(&self, cfg: &Config) -> i64 {
        let saved = self.engine.store.get_setting(OFFSET_KEY).unwrap_or_default();
        saved.split_once(':').filter(|(bot, _)| cfg.token.split(':').next() == Some(*bot)).and_then(|(_, n)| n.parse().ok()).unwrap_or(0)
    }

    fn save_offset(&self, cfg: &Config, offset: i64) {
        let bot = cfg.token.split(':').next().unwrap_or_default();
        if let Err(e) = self.engine.store.set_setting(OFFSET_KEY, &format!("{bot}:{offset}")) {
            tracing::warn!("[telegram] could not save the message position: {e}");
        }
    }

    fn set_error(&self, message: &str) {
        if self.engine.store.get_setting(ERROR_KEY).unwrap_or_default() != message {
            let _ = self.engine.store.set_setting(ERROR_KEY, message);
        }
    }

    /// Sends plain text to the linked chat. Link previews stay off: Telegram would fetch every
    /// address an agent writes, which could carry data out.
    async fn send(&self, text: &str, buttons: Buttons) {
        let Some(cfg) = load(&self.engine.store) else { return };
        let Some(chat) = cfg.chat_id else { return };
        let api = self.api(&cfg);
        let parts = split(text, MESSAGE_UNITS);
        for (i, part) in parts.iter().enumerate() {
            let mut body = json!({ "chat_id": chat, "text": part, "link_preview_options": { "is_disabled": true } });
            if i + 1 == parts.len() && !buttons.is_empty() {
                body["reply_markup"] = json!({ "inline_keyboard": buttons });
            }
            if let Err(e) = api.call("sendMessage", body).await {
                tracing::warn!("[telegram] could not send a message: {}", e.message);
                return;
            }
        }
    }

    async fn handle(self: &Arc<Self>, token: &str, update: &Value) {
        // Loaded again for each update: the one before may have linked the chat.
        let Some(cfg) = load(&self.engine.store).filter(|c| c.token == token) else { return };
        let press = &update["callback_query"];
        let (from, message) =
            if press.is_object() { (&press["from"], &press["message"]) } else { (&update["message"]["from"], &update["message"]) };
        if message["chat"]["type"] != "private" {
            return;
        }
        let Some(user) = from["id"].as_i64() else { return };
        let text = message["text"].as_str().unwrap_or("").trim();
        if !press.is_object() {
            if let Some(code) = text.strip_prefix("/start ").map(str::trim) {
                if cfg.pair_code.as_deref() == Some(code) {
                    return self.link(code, user, from).await;
                }
            }
        }
        if cfg.chat_id != Some(user) {
            return;
        }
        if press.is_object() {
            self.pressed(&cfg, press).await;
        } else {
            self.message(&cfg, text).await;
        }
    }

    async fn link(&self, code: &str, user: i64, from: &Value) {
        let name = match from["username"].as_str() {
            Some(u) => format!("@{u}"),
            None => from["first_name"].as_str().unwrap_or("Telegram user").to_string(),
        };
        self.stop_run();
        let saved = update(&self.engine.store, |cfg| {
            cfg.map(|mut c| {
                if c.pair_code.as_deref() == Some(code) {
                    c.pair_code = None;
                    c.chat_id = Some(user);
                    c.linked_name = Some(name);
                    c.session_id = format!("telegram-{}", new_id());
                }
                c
            })
        });
        match saved {
            Ok(()) => self.send(&format!("Connected. Only this account can use the bot.\n\n{}", help()), vec![]).await,
            Err(e) => tracing::warn!("[telegram] could not link the chat: {e}"),
        }
    }

    async fn message(self: &Arc<Self>, cfg: &Config, text: &str) {
        if text.is_empty() {
            return self.send("I can only read text messages.", vec![]).await;
        }
        let feedback = self.state().feedback.take();
        if let Some(command) = text.strip_prefix('/') {
            // "/new@my_bot" is how Telegram writes a command picked from its menu in some places.
            let command = command.split([' ', '@', '\n']).next().unwrap_or("");
            return self.command(cfg, command).await;
        }
        if let Some((project, task)) = feedback {
            return self.request_changes(project, task, text).await;
        }
        let run = self.running();
        if let Some(run) = &run {
            if let Some(q) = self.engine.activity.list_questions().into_iter().find(|q| &q.run_id == run) {
                self.engine.activity.resolve_question(&q.id, json!({ "answer": text }));
                return;
            }
            return self.send("Still working on your last message. Send /stop to stop it.", vec![]).await;
        }
        self.start_chat(cfg, text);
    }

    async fn command(&self, cfg: &Config, command: &str) {
        match command {
            "projects" => {
                let projects = self.engine.store.list_projects();
                let current = cfg.project.as_ref().and_then(|id| projects.iter().find(|p| &p.id == id)).map_or("none", |p| p.name.as_str());
                let none = vec![button("No project", "p:".into())];
                let rows = projects.iter().map(|p| vec![button(&p.name, format!("p:{}", p.id))]);
                self.send(
                    &format!("Project: {current}\nChoosing one starts a new conversation."),
                    std::iter::once(none).chain(rows).take(MAX_BUTTONS).collect(),
                )
                .await;
            }
            "agents" => {
                let none = vec![button("No agent (automatic model)", "g:".into())];
                let agents = self.engine.store.list_agents().into_iter().filter(|a| a.enabled);
                let rows = agents.map(|a| (format!("g:{}", a.name), a.name)).filter(|(data, _)| data.len() <= MAX_BUTTON_DATA);
                let rows = rows.map(|(data, name)| vec![button(&name, data)]);
                let current = cfg.model.trim_start_matches("agent/");
                self.send(
                    &format!("Answering now: {current}\nChoosing one starts a new conversation."),
                    std::iter::once(none).chain(rows).take(MAX_BUTTONS).collect(),
                )
                .await;
            }
            "new" => {
                self.stop_run();
                let reply = self.new_session(|_| {}).map_or_else(|e| e, |()| "New conversation. What should I do?".into());
                self.send(&reply, vec![]).await;
            }
            "stop" => {
                let reply = if self.stop_run() { "Stopped." } else { "Nothing is running." };
                self.send(reply, vec![]).await;
            }
            _ => self.send(&help(), vec![]).await,
        }
    }

    /// A session keeps its project and agent, so a change of either needs a new one.
    fn new_session(&self, change: impl FnOnce(&mut Config)) -> Result<(), String> {
        update(&self.engine.store, |cfg| {
            cfg.map(|mut c| {
                change(&mut c);
                c.session_id = format!("telegram-{}", new_id());
                c
            })
        })
    }

    fn running(&self) -> Option<String> {
        self.state().run.as_ref().filter(|(_, task)| !task.is_finished()).map(|(id, _)| id.clone())
    }

    /// Whether anything was running.
    fn stop_run(&self) -> bool {
        let Some((id, task)) = self.state().run.take().filter(|(_, task)| !task.is_finished()) else { return false };
        task.abort();
        self.engine.cancel_subagent(&id);
        true
    }

    fn start_chat(self: &Arc<Self>, cfg: &Config, text: &str) {
        let run_id = format!("tg_{}", new_id());
        let body = json!({ "model": cfg.model, "stream": false, "messages": [{ "role": "user", "content": text }] });
        let opts = ChatOptions {
            session_id: Some(cfg.session_id.clone()),
            run_id: Some(run_id.clone()),
            project: cfg.project.clone(),
            mcp_allowed: true,
            // Changes always wait for a button press, whatever the agent itself is set to.
            inherited_policy: Some(ToolPolicy { approval: Some("manual_for_writes".into()), ..Default::default() }),
            source: Some("telegram".into()),
            ..Default::default()
        };
        let bot = self.clone();
        let (api, chat) = (self.api(cfg), cfg.chat_id);
        let task = tokio::spawn(async move {
            let _work = bot.engine.activity.begin_work();
            let typing = async {
                loop {
                    let _ = api.once("sendChatAction", &json!({ "chat_id": chat, "action": "typing" }), Duration::from_secs(10)).await;
                    tokio::time::sleep(Duration::from_millis(4500)).await;
                }
            };
            let reply = tokio::select! {
                r = bot.engine.chat_completions_with_options(None, body, opts) => r,
                () = typing => return,
            };
            let text = match &reply {
                Ok(ChatReply::Json(v)) => {
                    v["choices"][0]["message"]["content"].as_str().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("(empty answer)")
                }
                Ok(ChatReply::Stream(_)) => "(the answer could not be read)",
                Err(e) => &format!("⚠️ {}", e.message()),
            };
            bot.send(text, vec![]).await;
        });
        self.state().run = Some((run_id, task.abort_handle()));
    }

    /// Handled one after the other, so a second press on the same button finds the work done.
    async fn pressed(self: &Arc<Self>, cfg: &Config, press: &Value) {
        let api = self.api(cfg);
        let data = press["data"].as_str().unwrap_or("");
        let (kind, arg) = data.split_once(':').unwrap_or((data, ""));
        // Stops the spinner on the button at once; a merge can take a while.
        if let Err(e) = api.call("answerCallbackQuery", json!({ "callback_query_id": press["id"] })).await {
            tracing::debug!("[telegram] could not answer a button press: {}", e.message);
        }
        let outcome = match (kind, arg.split_once(':')) {
            ("a" | "d", _) => {
                let approve = kind == "a";
                match self.engine.activity.resolve_approval(arg, approve) {
                    true if approve => "✅ Approved".to_string(),
                    true => "❌ Denied".to_string(),
                    false => "⌛ Already answered or expired".to_string(),
                }
            }
            ("p", _) => {
                let project = (!arg.is_empty()).then(|| arg.to_string());
                let name = match &project {
                    None => "none".to_string(),
                    Some(id) => match self.engine.store.get_project(id) {
                        Some(p) => p.name,
                        None => return self.send("That project no longer exists.", vec![]).await,
                    },
                };
                self.stop_run();
                self.new_session(|c| c.project = project).map_or_else(|e| e, |()| format!("✅ Project: {name}"))
            }
            ("g", _) => {
                let model = if arg.is_empty() { "auto".to_string() } else { format!("agent/{arg}") };
                self.stop_run();
                let name = if arg.is_empty() { "automatic model" } else { arg };
                self.new_session(|c| c.model = model).map_or_else(|e| e, |()| format!("✅ Answering now: {name}"))
            }
            ("m", Some((project, task))) => match self.approve_ticket(project, task).await {
                Ok(done) => done,
                // The buttons stay, so it can be tried again.
                Err(e) => return self.send(&format!("⚠️ {e}"), vec![]).await,
            },
            ("c", Some((project, task))) => match self.in_review(project, task) {
                Ok(t) => {
                    self.state().feedback = Some((project.into(), task.into()));
                    return self.send(&format!("What should change in {}? Your next message goes to the agent.", t.task.key), vec![]).await;
                }
                Err(e) => e,
            },
            _ => return,
        };
        let message = &press["message"];
        let text = format!("{}\n\n{outcome}", message["text"].as_str().unwrap_or("").trim());
        let edit = json!({ "chat_id": cfg.chat_id, "message_id": message["message_id"], "text": text.trim(),
            "link_preview_options": { "is_disabled": true } });
        if api.call("editMessageText", edit).await.is_err() {
            self.send(&outcome, vec![]).await;
        }
    }

    /// An old message keeps its buttons, so what they do is checked against the ticket as it is now.
    fn in_review(&self, project: &str, task: &str) -> Result<ProjectTaskDetail, String> {
        let ticket = self.engine.store.get_task_detail(project, task)?.ok_or("That ticket no longer exists.")?;
        if ticket.task.status == "in_review" {
            Ok(ticket)
        } else {
            Err(format!("{} is not waiting for review any more.", ticket.task.key))
        }
    }

    async fn approve_ticket(&self, project: &str, task: &str) -> Result<String, String> {
        let ticket = match self.in_review(project, task) {
            Ok(t) => t,
            Err(e) => return Ok(e),
        };
        let _work = self.engine.activity.begin_work();
        let path = Path((project.to_string(), task.to_string()));
        let _ = tasks::handle_approve_task(State(self.engine.clone()), HeaderMap::new(), path, None).await.map_err(|e| e.to_string())?;
        Ok(format!("✅ {} approved", ticket.task.key))
    }

    async fn request_changes(&self, project: String, task: String, feedback: &str) {
        let ticket = match self.in_review(&project, &task) {
            Ok(t) => t,
            Err(e) => return self.send(&e, vec![]).await,
        };
        let payload = Json(tasks::RequestChangesPayload { feedback: feedback.to_string() });
        let sent = tasks::handle_request_task_changes(State(self.engine.clone()), HeaderMap::new(), Path((project, task)), payload).await;
        let reply = match sent {
            Ok(_) => format!("🔁 {} is being changed. You get a message when it is ready.", ticket.task.key),
            Err(e) => format!("⚠️ {e}"),
        };
        self.send(&reply, vec![]).await;
    }

    /// Watches the gateway's events and tells the user what needs them.
    async fn report(self: Arc<Self>) {
        let mut events = self.engine.activity.subscribe();
        loop {
            match events.recv().await {
                Ok(e) => match e.phase.as_str() {
                    "awaiting_approval" | "awaiting_answer" => self.send_waiting().await,
                    "task_run_finished" => self.send_ticket(&e).await,
                    _ => {}
                },
                // Missed events may have been approvals; those can still be found.
                Err(RecvError::Lagged(_)) => self.send_waiting().await,
                Err(RecvError::Closed) => return,
            }
        }
    }

    /// Whether `run` is the chat running here or one of its subagents.
    fn is_ours(&self, run: &str) -> bool {
        let Some(ours) = self.running() else { return false };
        let mut id = run.to_string();
        for _ in 0..8 {
            if id == ours {
                return true;
            }
            match self.engine.activity.get_run(&id).and_then(|r| r.parent_id) {
                Some(parent) => id = parent,
                None => return false,
            }
        }
        false
    }

    async fn send_waiting(&self) {
        let Some(cfg) = load(&self.engine.store).filter(|c| c.chat_id.is_some()) else { return };
        let approvals = self.engine.activity.list_approvals();
        let questions = self.engine.activity.list_questions();
        let mut fresh = Vec::new();
        {
            let mut state = self.state();
            state.sent.retain(|id| approvals.iter().any(|a| &a.id == id) || questions.iter().any(|q| &q.id == id));
            fresh.extend(
                approvals.iter().map(|a| &a.id).chain(questions.iter().map(|q| &q.id)).filter(|id| state.sent.insert((*id).clone())),
            );
        }
        for a in approvals.iter().filter(|a| fresh.contains(&&a.id) && (cfg.notify || self.is_ours(&a.run_id))) {
            let buttons = vec![vec![button("✅ Approve", format!("a:{}", a.id)), button("❌ Deny", format!("d:{}", a.id))]];
            self.send(&approval_text(a), buttons).await;
        }
        // Only for chats from here: an answer is plain text, so it must be clear what it belongs to.
        for q in questions.iter().filter(|q| fresh.contains(&&q.id) && self.running().as_ref() == Some(&q.run_id)) {
            self.send(&question_text(&q.questions), vec![]).await;
        }
    }

    async fn send_ticket(&self, event: &ActivityEvent) {
        if !load(&self.engine.store).is_some_and(|c| c.notify && c.chat_id.is_some()) {
            return;
        }
        let Some(task) = event.target.as_deref() else { return };
        let Ok(Some(ticket)) = self.engine.store.get_task_detail(&event.id, task) else { return };
        let Some(run) = ticket.runs.first() else { return };
        let (icon, buttons) = match run.outcome.as_str() {
            "succeeded" => {
                let ids = format!("{}:{task}", event.id);
                ("✅", vec![vec![button("✅ Approve & merge", format!("m:{ids}")), button("✏️ Request changes", format!("c:{ids}"))]])
            }
            "failed" => ("❌", vec![]),
            _ => return, // the user stopped it
        };
        let project = self.engine.store.get_project(&event.id).map(|p| p.name).unwrap_or_default();
        let (summary, _) = clip(run.summary.trim(), DETAIL_UNITS);
        self.send(&format!("{icon} {}\n{}\n{project}\n\n{summary}", event.message, ticket.task.title), buttons).await;
    }
}

fn help() -> String {
    let commands: String = COMMANDS.iter().map(|(c, d)| format!("/{c}: {d}\n")).collect();
    format!("Write what you need and an agent answers. Anything that changes something asks you first.\n\n{commands}")
}

fn approval_text(a: &PendingApproval) -> String {
    let who = a.agent.as_deref().unwrap_or("An agent");
    let args = serde_json::to_string_pretty(&a.arguments).unwrap_or_default();
    let (shown, cut) = clip(&args, DETAIL_UNITS);
    let more = if cut { "\n\n⚠️ Not everything is shown. Open EAY Workspace to see all of it before you approve." } else { "" };
    format!("🔐 {who} wants to run {}\n\n{shown}{more}", a.tool)
}

fn question_text(questions: &Value) -> String {
    let mut text = String::from("❓ The agent needs an answer. Reply in one message.\n");
    for (i, q) in questions.as_array().into_iter().flatten().enumerate() {
        text += &format!("\n{}. {}\n", i + 1, q["question"].as_str().unwrap_or(""));
        for option in q["options"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            text += &format!("   • {option}\n");
        }
    }
    text
}

/// Byte position after which `text` has more than `max` UTF-16 units, the way Telegram counts.
fn cut_at(text: &str, max: usize) -> Option<usize> {
    let mut units = 0;
    text.char_indices()
        .find(|(_, c)| {
            units += c.len_utf16();
            units > max
        })
        .map(|(i, _)| i)
}

/// The start of `text`, and whether something was left out.
fn clip(text: &str, max: usize) -> (&str, bool) {
    cut_at(text, max).map_or((text, false), |i| (&text[..i], true))
}

/// Cuts a long text into messages, at a line end when there is one in the second half.
fn split(text: &str, max: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text.trim();
    while let Some(limit) = cut_at(rest, max) {
        let end = rest[..limit].rfind('\n').filter(|i| *i > limit / 2).unwrap_or(limit);
        parts.push(rest[..end].trim_end());
        rest = rest[end..].trim_start_matches('\n');
    }
    if !rest.is_empty() {
        parts.push(rest);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_split_at_lines_within_telegrams_limit() {
        assert_eq!(split("  hello\n", 10), ["hello"]);
        assert_eq!(split("aaaaaa\nbbbbbb", 10), ["aaaaaa", "bbbbbb"]);
        assert_eq!(split("aaaaaaaaaaaa", 10), ["aaaaaaaaaa", "aa"]);
        // An emoji counts as two units and is never cut in half.
        assert_eq!(split("😀😀😀", 5), ["😀😀", "😀"]);
        assert!(split("", 10).is_empty());
    }

    #[test]
    fn an_approval_says_when_its_arguments_are_cut() {
        let approval = |text: String| PendingApproval {
            id: "apr_1".into(),
            run_id: "r".into(),
            agent: None,
            tool: "write_file".into(),
            arguments: json!({ "text": text }),
            created_at: 0.0,
            expires_at: 0.0,
        };
        assert!(!approval_text(&approval("short".into())).contains("Not everything"));
        let long = approval_text(&approval("x".repeat(9000)));
        assert!(long.contains("Not everything is shown"));
        assert_eq!(split(&long, MESSAGE_UNITS).len(), 1);
    }
}
