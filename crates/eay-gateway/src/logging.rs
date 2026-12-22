//! Log output of the `eay-gateway` binary: `tracing` events on stderr.

use std::io::{self, Write};
use tracing_subscriber::{filter::LevelFilter, filter::Targets, fmt, layer::SubscriberExt, util::SubscriberInitExt};

/// Masks credentials before a log line reaches stderr: upstream errors can quote the key they rejected,
/// and HTTP client errors include the URL with any token in its query.
/// The formatter hands over one whole event per `write`.
struct Redacted<W>(W);

impl<W: Write> Write for Redacted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let line = eay_gateway::core::engine::redact_text(&String::from_utf8_lossy(buf));
        self.0.write_all(hide_url_queries(&line).as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn hide_url_queries(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for word in line.split_inclusive(|c: char| c.is_whitespace() || matches!(c, '"' | ')' | '>' | ',')) {
        match word.find("://").and_then(|at| word[at..].find('?').map(|q| at + q)) {
            Some(q) => {
                out.push_str(&word[..q]);
                out.push_str("?[REDACTED]");
                out.extend(word.chars().last().filter(|c| !c.is_alphanumeric()));
            }
            None => out.push_str(word),
        }
    }
    out
}

/// `level` applies to the gateway only. Libraries stay at warnings: at debug level an HTTP client can
/// print request headers, and those carry credentials.
fn targets(level: LevelFilter) -> Targets {
    Targets::new().with_default(level.min(LevelFilter::WARN)).with_target("eay_gateway", level).with_target("eay_codemap", level)
}

/// Installs the subscriber. `level` is off, error, warn (default), info, debug or trace.
pub fn init(level: Option<&str>) -> Result<(), String> {
    let level = match level {
        Some(l) => {
            l.trim().parse().map_err(|_| format!("invalid EAY_GATEWAY_LOG value: {l} (use off, error, warn, info, debug or trace)"))?
        }
        None => LevelFilter::WARN,
    };
    let output = fmt::layer().with_ansi(false).with_writer(|| Redacted(io::stderr()));
    tracing_subscriber::registry().with(targets(level)).with(output).try_init().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use tracing::Level;

    #[test]
    fn keys_are_masked_in_log_lines() {
        let mut out = Vec::new();
        Redacted(&mut out).write_all(b"HTTP 401: bad key sk-proj-1234567890abcdef\n").unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "HTTP 401: bad key sk-proj-[REDACTED]\n");
    }

    #[test]
    fn url_queries_are_hidden() {
        let line = "tools/list failed: error sending request for url (https://mcp.example/sse?apiKey=abc123) ok?\n";
        assert_eq!(hide_url_queries(line), "tools/list failed: error sending request for url (https://mcp.example/sse?[REDACTED]) ok?\n");
    }

    #[test]
    fn a_verbose_level_does_not_reach_http_libraries() {
        let t = targets(LevelFilter::TRACE);
        assert!(t.would_enable("eay_gateway_core::mcp", &Level::TRACE));
        assert!(t.would_enable("h2::client", &Level::WARN));
        assert!(!t.would_enable("h2::client", &Level::INFO));
        assert!(!targets(LevelFilter::OFF).would_enable("h2::client", &Level::ERROR));
    }
}
