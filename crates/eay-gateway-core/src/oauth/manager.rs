//! In-memory OAuth session bookkeeping: pending sessions, poll gating and callback-listener handles.

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct OAuthSession {
    pub id: String,
    pub provider: String,
    pub account_id: Option<String>,
    pub kind: String,
    pub code_verifier: Option<String>,
    pub device_code: Option<String>,
    /// kimi: device identity sent as X-Msh-Device-Id on every request
    pub device_id: Option<String>,
    pub interval: u64,
    pub expires_at: Instant,
}

#[derive(Clone)]
pub struct OAuthManager {
    sessions: Arc<RwLock<HashMap<String, OAuthSession>>>,
    /// One callback listener per port; a newer login replaces an older pending one.
    pub(super) listeners: Arc<RwLock<HashMap<u16, tokio::task::AbortHandle>>>,
    /// Earliest time each device session may hit the provider again.
    next_poll: Arc<RwLock<HashMap<String, Instant>>>,
    /// Sessions with a poll currently talking to the provider. A device code is
    /// single-use: a second overlapping poll would redeem it again, get an error
    /// (`bad_verification_code` / `expired_token`) and tear the session down while
    /// the first poll is still saving the account.
    in_flight: Arc<RwLock<std::collections::HashSet<String>>>,
}

/// Releases a session's in-flight slot when the poll finishes (any return path).
pub struct PollGuard {
    in_flight: Arc<RwLock<std::collections::HashSet<String>>>,
    session_id: String,
}

impl Drop for PollGuard {
    fn drop(&mut self) {
        self.in_flight.write().remove(&self.session_id);
    }
}

impl Default for OAuthManager {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthManager {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            listeners: Arc::new(RwLock::new(HashMap::new())),
            next_poll: Arc::new(RwLock::new(HashMap::new())),
            in_flight: Arc::new(RwLock::new(std::collections::HashSet::new())),
        }
    }

    /// Claims the session for one poll; `None` while another poll is still running.
    pub fn begin_poll(&self, session_id: &str) -> Option<PollGuard> {
        if !self.in_flight.write().insert(session_id.to_string()) {
            return None;
        }
        Some(PollGuard { in_flight: self.in_flight.clone(), session_id: session_id.to_string() })
    }

    /// Device flows (RFC 8628) answer `slow_down` and never issue the token while a
    /// client polls faster than the interval, so the UI timer is gated here.
    pub fn poll_allowed(&self, session_id: &str) -> bool {
        let Some(interval) = self.sessions.read().get(session_id).map(|s| s.interval) else { return true };
        let now = Instant::now();
        let mut next = self.next_poll.write();
        if next.get(session_id).is_some_and(|t| now < *t) {
            return false;
        }
        // Small 400ms grace so a frontend timer set to `interval * 1000ms` never gets skipped for arriving 2ms early.
        let wait_ms = interval.saturating_mul(1000).saturating_sub(400).max(1000);
        next.insert(session_id.to_string(), now + Duration::from_millis(wait_ms));
        true
    }

    /// Adopts the provider's raised interval after `slow_down`.
    pub fn slow_down(&self, session_id: &str, interval: u64) {
        if let Some(s) = self.sessions.write().get_mut(session_id) {
            s.interval = interval;
        }
        self.next_poll.write().insert(session_id.to_string(), Instant::now() + Duration::from_secs(interval));
    }

    pub fn insert_session(&self, session: OAuthSession) {
        let mut map = self.sessions.write();
        // Prune expired
        map.retain(|_, s| s.expires_at > Instant::now());
        map.insert(session.id.clone(), session);
    }

    pub fn get_session(&self, session_id: &str) -> Option<OAuthSession> {
        let map = self.sessions.read();
        map.get(session_id).and_then(|s| if s.expires_at > Instant::now() { Some(s.clone()) } else { None })
    }

    pub fn remove_session(&self, session_id: &str) {
        self.next_poll.write().remove(session_id);
        let mut map = self.sessions.write();
        map.remove(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str) -> OAuthSession {
        OAuthSession {
            id: id.into(),
            provider: "kimi".into(),
            account_id: None,
            kind: "device".into(),
            code_verifier: None,
            device_code: Some("dc".into()),
            device_id: None,
            interval: 5,
            expires_at: Instant::now() + Duration::from_secs(60),
        }
    }

    #[test]
    fn an_inserted_session_can_be_read_back() {
        let mgr = OAuthManager::new();
        mgr.insert_session(session("s1"));
        assert_eq!(mgr.get_session("s1").map(|s| s.provider), Some("kimi".to_string()));
    }

    #[test]
    fn a_removed_session_is_gone() {
        let mgr = OAuthManager::new();
        mgr.insert_session(session("s1"));
        mgr.remove_session("s1");
        assert!(mgr.get_session("s1").is_none());
    }

    #[test]
    fn an_unknown_session_is_absent() {
        assert!(OAuthManager::new().get_session("nope").is_none());
    }

    #[test]
    fn a_second_poll_for_the_same_session_is_refused_while_one_runs() {
        let mgr = OAuthManager::new();
        let _first = mgr.begin_poll("s1").expect("first poll starts");
        assert!(mgr.begin_poll("s1").is_none());
    }

    #[test]
    fn dropping_the_guard_frees_the_session_for_the_next_poll() {
        let mgr = OAuthManager::new();
        drop(mgr.begin_poll("s1"));
        assert!(mgr.begin_poll("s1").is_some());
    }

    #[test]
    fn different_sessions_poll_independently() {
        let mgr = OAuthManager::new();
        let _a = mgr.begin_poll("a").expect("a starts");
        assert!(mgr.begin_poll("b").is_some());
    }
}
