//! MiniMax Code: device code + PKCE, Anthropic-compatible chat.

pub(super) const MINIMAX_CODE_CLIENT_ID: &str = "mcode-public";

/// (account host, agent host) per region.
pub(super) fn minimax_hosts(provider: &str) -> (&'static str, &'static str) {
    if provider == "minimax-code-global" {
        ("https://account.minimax.io", "https://agent.minimax.io")
    } else {
        ("https://account.minimax.cn", "https://agent.minimax.cn")
    }
}
