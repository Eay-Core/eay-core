use super::*;
use crate::store::now;
use serde_json::Value;
use std::collections::HashMap;

impl ActivityHub {
    pub fn attach_task(&self, id: &str, handle: tokio::task::AbortHandle) {
        self.tasks.lock().insert(id.to_string(), handle);
    }

    /// Marks the gateway as busy until the guard is dropped.
    pub fn begin_work(&self) -> WorkGuard {
        self.working.fetch_add(1, Ordering::SeqCst);
        WorkGuard(self.working.clone())
    }

    /// Whether stopping the gateway now would cut off an agent, a request or a terminal.
    pub fn is_busy(&self) -> bool {
        self.working.load(Ordering::SeqCst) > 0 || self.tasks.lock().values().any(|t| !t.is_finished())
    }

    /// Stops this run and every run it started. Returns the ids that were still going.
    /// Leaves go first, so aborting a parent cannot leave its children running.
    pub fn cancel_tree(&self, id: &str) -> Vec<String> {
        let ids = {
            let runs = self.runs.lock();
            let mut want = vec![id.to_string()];
            let mut i = 0;
            while i < want.len() && want.len() < 64 {
                let parent = want[i].clone();
                for r in runs.values() {
                    if r.parent_id.as_deref() == Some(parent.as_str()) && !want.iter().any(|w| w == &r.id) {
                        want.push(r.id.clone());
                    }
                }
                i += 1;
            }
            want
        };
        let mut stopped = Vec::new();
        for id in ids.into_iter().rev() {
            if self.cancel_one(&id) {
                stopped.push(id);
            }
        }
        stopped
    }

    /// Stops a running subagent and the runs under it. Returns false if none were running.
    pub fn cancel_run(&self, id: &str) -> bool {
        !self.cancel_tree(id).is_empty()
    }

    fn cancel_one(&self, id: &str) -> bool {
        let Some(h) = self.tasks.lock().remove(id) else { return false };
        h.abort();
        let Some(role) = self.mark_cancelled_inner(id) else { return true };
        self.emit_phase(id, None, Some(&role), "cancelled", "Cancelled", None, None);
        self.done.notify_waiters();
        true
    }

    /// Marks a run cancelled even when it has no task of its own (a client request that delegated).
    /// Returns it only when this call changed the phase.
    pub fn mark_cancelled(&self, id: &str) -> Option<SubagentRun> {
        let role = self.mark_cancelled_inner(id)?;
        let run = self.get_run(id)?;
        if run.parent_id.is_none() {
            self.notes.lock().remove(&run.id);
        }
        self.emit_phase(id, None, Some(&role), "cancelled", "Cancelled", None, None);
        self.done.notify_waiters();
        Some(run)
    }

    fn mark_cancelled_inner(&self, id: &str) -> Option<String> {
        let mut runs = self.runs.lock();
        let run = runs.get_mut(id)?;
        if run.is_finished() {
            return None;
        }
        run.phase = "cancelled".into();
        run.status_message = "Cancelled".into();
        run.updated_at = now();
        Some(run.role.clone())
    }

    /// The root of this run: the client request, or this id when nothing started it.
    pub fn team_root(&self, id: &str) -> String {
        let runs = self.runs.lock();
        let mut current = id.to_string();
        for _ in 0..8 {
            match runs.get(&current).and_then(|r| r.parent_id.clone()) {
                Some(parent) => current = parent,
                None => break,
            }
        }
        current
    }

    /// Posts a note on a run's thread and returns the thread. An empty message only reads.
    /// Other runs cannot see it. The thread is dropped when the root run finishes.
    pub fn team_post(&self, root: &str, from: &str, message: &str) -> String {
        const MAX_NOTES: usize = 40;
        const MAX_CHARS: usize = 500;
        let text: String = message.trim().chars().take(MAX_CHARS).collect();
        let mut notes = self.notes.lock();
        let log = notes.entry(root.to_string()).or_default();
        if !text.is_empty() {
            log.push((from.trim().to_string(), text));
            if log.len() > MAX_NOTES {
                let drop_n = log.len() - MAX_NOTES;
                log.drain(0..drop_n);
            }
        }
        if log.is_empty() {
            "(no notes yet)".into()
        } else {
            log.iter().map(|(who, text)| format!("[{who}] {text}")).collect::<Vec<_>>().join("\n")
        }
    }

    /// Waits until the run finishes or `timeout` passes; returns its latest state.
    pub async fn wait_run(&self, id: &str, timeout: std::time::Duration) -> Option<SubagentRun> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.done.notified();
            let run = self.get_run(id)?;
            if run.is_finished() {
                return Some(run);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.get_run(id);
            }
        }
    }

    pub fn finish_run(&self, id: &str, output: Option<String>, error: Option<String>) -> Option<SubagentRun> {
        self.tasks.lock().remove(id);
        let finished = self.finish_inner(id, output, error)?;
        if finished.parent_id.is_none() {
            self.notes.lock().remove(&finished.id);
        }
        self.done.notify_waiters();
        Some(finished)
    }

    fn finish_inner(&self, id: &str, output: Option<String>, error: Option<String>) -> Option<SubagentRun> {
        let mut runs = self.runs.lock();
        let run = runs.get_mut(id)?;
        // Cancel wins. A task that finishes after it was stopped must not flip the run back.
        if run.is_finished() {
            return None;
        }
        run.updated_at = now();
        if let Some(err) = error {
            run.phase = "failed".into();
            run.status_message = err.clone();
            run.error = Some(err);
        } else {
            run.phase = "completed".into();
            run.status_message = "Completed".into();
            run.output = output;
        }
        Some(run.clone())
    }

    /// Restores finished runs saved in the store so history survives restarts.
    pub fn restore_runs(&self, saved: Vec<SubagentRun>) {
        let mut runs = self.runs.lock();
        for r in saved {
            runs.entry(r.id.clone()).or_insert(r);
        }
        prune_finished(&mut runs);
    }

    pub fn list_runs(&self) -> Vec<SubagentRun> {
        let mut out: Vec<SubagentRun> = self.runs.lock().values().cloned().collect();
        out.sort_by(|a, b| b.created_at.partial_cmp(&a.created_at).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    /// Runs as a forest: every run whose parent is not itself a known run becomes a root (its
    /// parent is a client request or nothing), and children nest under `children`. Newest roots
    /// first, children in start order, so the tree reads like the order work was handed out.
    pub fn run_tree(&self) -> Vec<Value> {
        let runs = self.list_runs();
        let ids: std::collections::HashSet<&str> = runs.iter().map(|r| r.id.as_str()).collect();
        let mut children: HashMap<&str, Vec<&SubagentRun>> = HashMap::new();
        for r in &runs {
            if let Some(p) = r.parent_id.as_deref().filter(|p| ids.contains(p)) {
                children.entry(p).or_default().push(r);
            }
        }
        for v in children.values_mut() {
            v.sort_by(|a, b| a.created_at.partial_cmp(&b.created_at).unwrap_or(std::cmp::Ordering::Equal));
        }
        fn node(r: &SubagentRun, children: &HashMap<&str, Vec<&SubagentRun>>, depth: usize) -> Value {
            let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
            // Depth is bounded by the delegate limit; the guard only protects against bad data.
            let kids: Vec<Value> = if depth < 16 {
                children.get(r.id.as_str()).map(|c| c.iter().map(|k| node(k, children, depth + 1)).collect()).unwrap_or_default()
            } else {
                Vec::new()
            };
            v["children"] = Value::Array(kids);
            v
        }
        runs.iter().filter(|r| !r.parent_id.as_deref().is_some_and(|p| ids.contains(p))).map(|r| node(r, &children, 0)).collect()
    }

    pub fn get_run(&self, id: &str) -> Option<SubagentRun> {
        self.runs.lock().get(id).cloned()
    }

    pub fn delete_run(&self, id: &str) -> bool {
        self.cancel_run(id);
        self.runs.lock().remove(id).is_some()
    }
}

/// Drops the oldest finished runs beyond `MAX_KEPT_RUNS`; running ones are never dropped.
pub(super) fn prune_finished(runs: &mut HashMap<String, SubagentRun>) {
    let mut finished: Vec<(f64, String)> = runs.values().filter(|r| r.is_finished()).map(|r| (r.updated_at, r.id.clone())).collect();
    if finished.len() <= MAX_KEPT_RUNS {
        return;
    }
    finished.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_, id) in finished.into_iter().take(runs.len().saturating_sub(MAX_KEPT_RUNS)) {
        runs.remove(&id);
    }
}
