//! Why the gateway refused or could not serve a request.
//!
//! Every variant maps to one HTTP status and renders as an OpenAI-style error body
//! (`{"error": {"message": ..., "type": "gateway_error"}}`), so clients see the same wire format as before.

use serde_json::{json, Value};

/// A request the gateway refused or couldn't serve.
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    /// 400: the request itself is unusable.
    #[error("{0}")]
    BadRequest(String),
    /// 403: the key may not do this.
    #[error("{0}")]
    Forbidden(String),
    /// 404: a project, team or agent the request names does not exist.
    #[error("{0}")]
    NotFound(String),
    /// 409: the request clashes with the state of a session or run.
    #[error("{0}")]
    Conflict(String),
    /// 429: a rate limit or budget is used up.
    #[error("{0}")]
    RateLimited(String),
    /// 502: no upstream could answer.
    #[error("{0}")]
    BadGateway(String),
}

impl ChatError {
    /// HTTP status code this error is served with.
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::Forbidden(_) => 403,
            Self::NotFound(_) => 404,
            Self::Conflict(_) => 409,
            Self::RateLimited(_) => 429,
            Self::BadGateway(_) => 502,
        }
    }

    /// Human-readable explanation, without any JSON envelope.
    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::RateLimited(m)
            | Self::BadGateway(m) => m,
        }
    }

    /// OpenAI-style JSON error body.
    pub fn body(&self) -> Value {
        json!({ "error": { "message": self.message(), "type": "gateway_error" } })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_variant_maps_to_its_http_status() {
        let cases = [
            (ChatError::BadRequest(String::new()), 400),
            (ChatError::Forbidden(String::new()), 403),
            (ChatError::NotFound(String::new()), 404),
            (ChatError::Conflict(String::new()), 409),
            (ChatError::RateLimited(String::new()), 429),
            (ChatError::BadGateway(String::new()), 502),
        ];
        for (err, status) in cases {
            assert_eq!(err.status(), status, "{err:?}");
        }
    }

    #[test]
    fn body_is_an_openai_style_gateway_error() {
        let body = ChatError::NotFound("Team 'x' not found".into()).body();
        assert_eq!(body, json!({ "error": { "message": "Team 'x' not found", "type": "gateway_error" } }));
    }

    #[test]
    fn display_is_the_bare_message() {
        assert_eq!(ChatError::RateLimited("slow down".into()).to_string(), "slow down");
    }
}
