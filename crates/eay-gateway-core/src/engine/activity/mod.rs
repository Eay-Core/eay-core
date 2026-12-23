use crate::store::now;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;

mod meta;
mod runs;
pub use meta::*;
use runs::*;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanStep {
    pub title: String,
    /// One of: pending, in_progress, done, skipped, failed
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ActivityMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Full project-relative path (e.g. `src/components/App.tsx`) for opening files/diffs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Source path when a file is moved/renamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Compact diff preview for file edits/writes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Short preview of tool output for expandable inspection in UI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    /// Ordered live checklist steps emitted by `update_steps`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<PlanStep>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// `ui_action` events: what the workspace should do (`{ "kind": "set_theme", ... }`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityEvent {
    pub id: String,
    pub parent_id: Option<String>,
    pub agent: Option<String>,
    /// One of: queued, preparing, routing, waiting_upstream, thinking, generating, calling_tool, failover, completed, failed
    pub phase: String,
    pub message: String,
    pub target: Option<String>,
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<ActivityMeta>,
    pub ts: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentRun {
    pub id: String,
    pub parent_session: Option<String>,
    pub role: String,
    pub model: String,
    pub phase: String,
    pub status_message: String,
    pub target: Option<String>,
    pub tool: Option<String>,
    pub created_at: f64,
    pub updated_at: f64,
    pub output: Option<String>,
    pub error: Option<String>,
    /// Run or request that spawned this one (multi-agent trees).
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Virtual key the run was spawned under; its budget and limits apply.
    #[serde(default)]
    pub key_id: Option<String>,
}

impl SubagentRun {
    pub fn is_finished(&self) -> bool {
        matches!(self.phase.as_str(), "completed" | "failed" | "cancelled")
    }
}

/// Finished runs kept in memory; older ones live only in the store.
const MAX_KEPT_RUNS: usize = 200;

#[derive(Clone)]
pub struct ActivityHub {
    tx: broadcast::Sender<ActivityEvent>,
    recent: Arc<Mutex<VecDeque<ActivityEvent>>>,
    runs: Arc<Mutex<HashMap<String, SubagentRun>>>,
    tasks: Arc<Mutex<HashMap<String, tokio::task::AbortHandle>>>,
    /// Requests and terminals being served right now; see `begin_work`.
    working: Arc<AtomicUsize>,
    /// Caps concurrent subagents so one prompt cannot fan out into hundreds of upstream calls.
    pub slots: Arc<tokio::sync::Semaphore>,
    done: Arc<tokio::sync::Notify>,
    approvals: Arc<Mutex<HashMap<String, PendingSlot>>>,
    questions: Arc<Mutex<HashMap<String, QuestionSlot>>>,
    /// Notes posted inside one run, keyed by the root run id. Shared by the lead and its workers only.
    notes: Arc<Mutex<TeamLog>>,
}

pub const MAX_CONCURRENT_SUBAGENTS: usize = 8;

/// A tool call waiting for a person to approve or deny it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: String,
    /// The request or subagent run that wants to call the tool.
    pub run_id: String,
    pub agent: Option<String>,
    pub tool: String,
    pub arguments: Value,
    pub created_at: f64,
    pub expires_at: f64,
}

/// Interactive follow-up question(s) raised by `eay_ask_user` waiting for the user's answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingQuestion {
    pub id: String,
    pub run_id: String,
    pub agent: Option<String>,
    pub questions: Value,
    pub created_at: f64,
    pub expires_at: f64,
}

type PendingSlot = (PendingApproval, tokio::sync::oneshot::Sender<bool>);
type QuestionSlot = (PendingQuestion, tokio::sync::oneshot::Sender<Value>);
/// Who posted a line on a run's team thread, and the text.
type TeamNote = (String, String);
type TeamLog = HashMap<String, Vec<TeamNote>>;

/// Takes an approval or question off the pending list once nobody waits for its answer. Also when
/// the client leaves and the run is dropped: an answer could not reach it any more.
struct Waiting<'a, T> {
    list: &'a Mutex<HashMap<String, T>>,
    id: &'a str,
}

impl<T> Drop for Waiting<'_, T> {
    fn drop(&mut self) {
        self.list.lock().remove(self.id);
    }
}

/// How long a tool call waits for approval before it counts as denied.
pub const APPROVAL_TIMEOUT_SECS: u64 = 300;
/// How long `eay_ask_user` waits for the user to submit answers before timing out.
pub const QUESTION_TIMEOUT_SECS: u64 = 600;

/// Held while a request or terminal is being served.
pub struct WorkGuard(Arc<AtomicUsize>);

impl Drop for WorkGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Default for ActivityHub {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            tx,
            recent: Arc::new(Mutex::new(VecDeque::with_capacity(100))),
            runs: Default::default(),
            tasks: Default::default(),
            working: Default::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SUBAGENTS)),
            done: Default::default(),
            approvals: Default::default(),
            questions: Default::default(),
            notes: Default::default(),
        }
    }
}

impl ActivityHub {
    pub fn subscribe(&self) -> broadcast::Receiver<ActivityEvent> {
        self.tx.subscribe()
    }

    pub fn recent_events(&self) -> Vec<ActivityEvent> {
        self.recent.lock().iter().cloned().collect()
    }

    pub fn emit(&self, ev: ActivityEvent) {
        if let Some(run) = self.runs.lock().get_mut(&ev.id) {
            // A run is over only when finish_run/cancel_run says so. The per-request
            // `completed`/`failed` events also fire for each turn inside a run (tool loops,
            // delegate), and must not end the run early.
            let terminal = matches!(ev.phase.as_str(), "completed" | "failed" | "cancelled");
            if !terminal && !run.is_finished() {
                run.phase = ev.phase.clone();
            }
            run.status_message = ev.message.clone();
            if ev.target.is_some() {
                run.target = ev.target.clone();
            }
            if ev.tool.is_some() {
                run.tool = ev.tool.clone();
            }
            run.updated_at = ev.ts;
        }
        {
            let mut q = self.recent.lock();
            if q.len() >= 100 {
                q.pop_front();
            }
            q.push_back(ev.clone());
        }
        let _ = self.tx.send(ev);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_phase(
        &self,
        id: &str,
        parent_id: Option<&str>,
        agent: Option<&str>,
        phase: &str,
        message: impl Into<String>,
        target: Option<&str>,
        tool: Option<&str>,
    ) {
        self.emit_with_meta(id, parent_id, agent, phase, message, target, tool, None);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_with_meta(
        &self,
        id: &str,
        parent_id: Option<&str>,
        agent: Option<&str>,
        phase: &str,
        message: impl Into<String>,
        target: Option<&str>,
        tool: Option<&str>,
        meta: Option<ActivityMeta>,
    ) {
        self.emit(ActivityEvent {
            id: id.to_string(),
            parent_id: parent_id.map(String::from),
            agent: agent.map(String::from),
            phase: phase.to_string(),
            message: message.into(),
            target: target.map(String::from),
            tool: tool.map(String::from),
            meta,
            ts: now(),
        });
    }

    pub fn create_run(&self, id: String, parent_session: Option<String>, role: String, model: String) -> SubagentRun {
        self.create_run_with(id, parent_session, role, model, None, None)
    }

    pub fn create_run_with(
        &self,
        id: String,
        parent_session: Option<String>,
        role: String,
        model: String,
        parent_id: Option<String>,
        key_id: Option<String>,
    ) -> SubagentRun {
        let ts = now();
        let run = SubagentRun {
            id: id.clone(),
            parent_session: parent_session.clone(),
            role: role.clone(),
            model,
            phase: "queued".into(),
            status_message: format!("Queued subagent '{role}'"),
            target: None,
            tool: None,
            created_at: ts,
            updated_at: ts,
            output: None,
            error: None,
            parent_id: parent_id.clone(),
            key_id,
        };
        {
            let mut runs = self.runs.lock();
            runs.insert(id.clone(), run.clone());
            prune_finished(&mut runs);
        }
        let parent = parent_id.as_deref().or(parent_session.as_deref());
        self.emit_phase(&id, parent, Some(&role), "queued", format!("Queued subagent '{role}'"), None, None);
        run
    }

    /// Parks a tool call until someone approves or denies it, or it times out (= denied).
    /// Emits `awaiting_approval` with the approval id so a console can show it.
    pub async fn request_approval(&self, run_id: &str, parent: Option<&str>, agent: Option<&str>, tool: &str, arguments: Value) -> bool {
        self.request_approval_for(run_id, parent, agent, tool, arguments, std::time::Duration::from_secs(APPROVAL_TIMEOUT_SECS)).await
    }

    pub async fn request_approval_for(
        &self,
        run_id: &str,
        parent: Option<&str>,
        agent: Option<&str>,
        tool: &str,
        arguments: Value,
        timeout: std::time::Duration,
    ) -> bool {
        let id = format!("apr_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let created_at = now();
        let pending = PendingApproval {
            id: id.clone(),
            run_id: run_id.to_string(),
            agent: agent.map(String::from),
            tool: tool.to_string(),
            arguments,
            created_at,
            expires_at: created_at + timeout.as_secs_f64(),
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.approvals.lock().insert(id.clone(), (pending, tx));
        let waiting = Waiting { list: &self.approvals, id: &id };
        self.emit_with_meta(
            run_id,
            parent,
            agent,
            "awaiting_approval",
            format!("Waiting for approval to run `{tool}` ({id})"),
            None,
            Some(tool),
            None,
        );
        let approved = matches!(tokio::time::timeout(timeout, rx).await, Ok(Ok(true)));
        drop(waiting);
        let (phase, msg) =
            if approved { ("approved", format!("Approved `{tool}`")) } else { ("denied", format!("Did not run `{tool}`: not approved")) };
        self.emit_phase(run_id, parent, agent, phase, msg, None, Some(tool));
        approved
    }

    pub fn list_approvals(&self) -> Vec<PendingApproval> {
        let mut v: Vec<PendingApproval> = self.approvals.lock().values().map(|(p, _)| p.clone()).collect();
        v.sort_by(|a, b| a.created_at.partial_cmp(&b.created_at).unwrap_or(std::cmp::Ordering::Equal));
        v
    }

    /// Answers a pending approval; false if it is unknown or already answered or expired.
    pub fn resolve_approval(&self, id: &str, approve: bool) -> bool {
        match self.approvals.lock().remove(id) {
            Some((_, tx)) => tx.send(approve).is_ok(),
            None => false,
        }
    }

    /// Parks an `eay_ask_user` tool call until the user submits answers or it times out.
    pub async fn request_user_answer(&self, run_id: &str, parent: Option<&str>, agent: Option<&str>, questions: Value) -> Option<Value> {
        let timeout = std::time::Duration::from_secs(QUESTION_TIMEOUT_SECS);
        let id = format!("ask_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let created_at = now();
        let pending = PendingQuestion {
            id: id.clone(),
            run_id: run_id.to_string(),
            agent: agent.map(String::from),
            questions,
            created_at,
            expires_at: created_at + timeout.as_secs_f64(),
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.questions.lock().insert(id.clone(), (pending, tx));
        let waiting = Waiting { list: &self.questions, id: &id };
        self.emit_with_meta(
            run_id,
            parent,
            agent,
            "awaiting_answer",
            format!("Waiting for user answer ({id})"),
            None,
            Some("eay_ask_user"),
            None,
        );
        let answer = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(val)) => Some(val),
            _ => None,
        };
        drop(waiting);
        if let Some(ref val) = answer {
            let preview = summarize_user_answers(val);
            let skipped = val.get("_skipped").is_some();
            let msg =
                if skipped { "User skipped follow-up questions".to_string() } else { "User answered follow-up questions".to_string() };
            self.emit_with_meta(
                run_id,
                parent,
                agent,
                "answered",
                msg,
                None,
                Some("eay_ask_user"),
                if preview.is_empty() {
                    None
                } else {
                    Some(ActivityMeta { action: Some("Answered".into()), output_preview: Some(preview), ..Default::default() })
                },
            );
        } else {
            self.emit_phase(run_id, parent, agent, "question_timeout", "Timed out waiting for user answer", None, Some("eay_ask_user"));
        }
        answer
    }

    pub fn list_questions(&self) -> Vec<PendingQuestion> {
        let mut v: Vec<PendingQuestion> = self.questions.lock().values().map(|(q, _)| q.clone()).collect();
        v.sort_by(|a, b| a.created_at.partial_cmp(&b.created_at).unwrap_or(std::cmp::Ordering::Equal));
        v
    }

    /// Delivers user answers to a pending `eay_ask_user` call; false if unknown or expired.
    pub fn resolve_question(&self, id: &str, answers: Value) -> bool {
        match self.questions.lock().remove(id) {
            Some((_, tx)) => tx.send(answers).is_ok(),
            None => false,
        }
    }
}

fn summarize_user_answers(val: &Value) -> String {
    let Some(obj) = val.as_object() else {
        return String::new();
    };
    let mut lines = Vec::new();
    for (k, v) in obj {
        if k == "_skipped" {
            continue;
        }
        let ans = match v {
            Value::String(s) => s.trim().to_string(),
            Value::Array(arr) => {
                arr.iter().filter_map(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")
            }
            other => other.to_string(),
        };
        if !ans.is_empty() {
            lines.push(format!("• {k}\n  → {ans}"));
        }
    }
    lines.join("\n")
}
