//! Typed failures of the OAuth login, refresh and import flows.
//!
//! `Display` renders the same human-readable text the gateway has always returned to its clients,
//! so the dashboard and API consumers see no change; callers that care can now match on the cause.

use std::fmt;

/// Why an OAuth login, token refresh, credential import or health check failed.
#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    /// The request to `who` never produced a response (DNS, TLS, timeout, connection reset...).
    #[error("{who}: {source}")]
    Transport {
        who: String,
        #[source]
        source: reqwest::Error,
    },
    /// `who` answered with a non-success HTTP status.
    #[error("{who}: HTTP {status}{}", Detail(.detail))]
    UpstreamStatus { who: String, status: u16, detail: Option<String> },
    /// The response body was not the JSON we expected.
    #[error("Invalid JSON response: {0}")]
    InvalidJson(#[source] reqwest::Error),
    /// `who` refused the request or answered with something unusable; `message` is its explanation.
    #[error("{who}: {message}")]
    Provider { who: String, message: String },
    /// A field the flow depends on is absent from the response of `who`.
    #[error("Missing {field} in {who} response")]
    MissingField { field: &'static str, who: String },
    /// The stored credential for `who` is no longer valid and the user must sign in again.
    #[error("{who}: session expired{}; log in again", Reason(.reason))]
    SessionExpired { who: String, reason: Option<String> },
    /// The pending login session is unknown or has timed out.
    #[error("Session expired or not found")]
    SessionNotFound,
    /// The browser redirect carried a `state` that does not belong to the pending login.
    #[error("State mismatch; start the login again")]
    StateMismatch,
    /// The device code expired before the user approved it.
    #[error("Device code expired. Please start over.")]
    DeviceCodeExpired,
    /// The user declined the login.
    #[error("Access was denied by the user.")]
    AccessDenied,
    /// The caller supplied unusable input (empty token, missing device code...).
    #[error("{0}")]
    InvalidInput(&'static str),
    /// The provider has no OAuth login flow.
    #[error("{provider} does not support OAuth login")]
    Unsupported { provider: String },
    /// A setting required to start the flow is missing.
    #[error("{0}")]
    NotConfigured(String),
    /// A local CLI/IDE login could not be found or read.
    #[error("{0}")]
    LocalCredentials(String),
    /// The account could not be persisted.
    #[error("Failed to save account: {0}")]
    Store(String),
}

impl OAuthError {
    /// Adapter for `map_err` on a failed request to `who`.
    pub(crate) fn transport(who: impl Into<String>) -> impl FnOnce(reqwest::Error) -> Self {
        let who = who.into();
        move |source| Self::Transport { who, source }
    }

    pub(crate) fn provider(who: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Provider { who: who.into(), message: message.into() }
    }

    pub(crate) fn missing(field: &'static str, who: impl Into<String>) -> Self {
        Self::MissingField { field, who: who.into() }
    }

    pub(crate) fn expired(who: impl Into<String>, reason: Option<&str>) -> Self {
        Self::SessionExpired { who: who.into(), reason: reason.map(str::to_owned) }
    }
}

/// ` <detail>` when present, nothing otherwise.
struct Detail<'a>(&'a Option<String>);

impl fmt::Display for Detail<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(d) if !d.is_empty() => write!(f, " {d}"),
            _ => Ok(()),
        }
    }
}

/// ` (<reason>)` when present, nothing otherwise.
struct Reason<'a>(&'a Option<String>);

impl fmt::Display for Reason<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(r) => write!(f, " ({r})"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_status_renders_detail_when_present() {
        let e = OAuthError::UpstreamStatus { who: "Kimi".into(), status: 401, detail: Some("bad token".into()) };
        assert_eq!(e.to_string(), "Kimi: HTTP 401 bad token");
    }

    #[test]
    fn upstream_status_omits_empty_detail() {
        let e = OAuthError::UpstreamStatus { who: "Kimi".into(), status: 502, detail: None };
        assert_eq!(e.to_string(), "Kimi: HTTP 502");
    }

    #[test]
    fn session_expired_renders_reason_in_parentheses() {
        assert_eq!(OAuthError::expired("Kiro", Some("no token")).to_string(), "Kiro: session expired (no token); log in again");
    }

    #[test]
    fn session_expired_without_reason_has_no_parentheses() {
        assert_eq!(OAuthError::expired("Zed", None).to_string(), "Zed: session expired; log in again");
    }

    #[test]
    fn missing_field_names_field_and_source() {
        assert_eq!(OAuthError::missing("access_token", "Claude").to_string(), "Missing access_token in Claude response");
    }

    #[test]
    fn provider_error_is_prefixed_with_who() {
        assert_eq!(OAuthError::provider("Trae", "no host").to_string(), "Trae: no host");
    }

    #[test]
    fn store_error_keeps_legacy_message() {
        assert_eq!(OAuthError::Store("disk full".into()).to_string(), "Failed to save account: disk full");
    }
}
