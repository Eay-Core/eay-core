//! CodeBuddy (Tencent): browser login polled by `state`, OpenAI-compatible chat.

// CodeBuddy (Tencent): browser login polled by `state`, OpenAI-compatible chat
// ----------------------------------------------------------------------------
pub(super) struct CodeBuddy {
    pub(super) host: &'static str,
    pub(super) platform: &'static str,
    pub(super) ide: &'static str,
    pub(super) auth_ua: &'static str,
    pub(super) chat_ua: &'static str,
}

/// shortcut: client versions are pinned; bump them if CodeBuddy starts rejecting old clients.
pub(super) fn codebuddy(provider: &str) -> CodeBuddy {
    if provider == "codebuddy-intl" {
        CodeBuddy {
            host: "www.codebuddy.ai",
            platform: "ide",
            ide: "IDE",
            auth_ua: "IDE/2.63.2 CodeBuddy/2.63.2",
            chat_ua: "IDE/2.108.1 CodeBuddy/2.108.1",
        }
    } else {
        CodeBuddy {
            host: "copilot.tencent.com",
            platform: "CLI",
            ide: "CLI",
            auth_ua: "CLI/2.63.2 CodeBuddy/2.63.2",
            chat_ua: "CLI/2.108.1 CodeBuddy/2.108.1",
        }
    }
}

pub(super) fn codebuddy_auth(r: reqwest::RequestBuilder, cb: &CodeBuddy) -> reqwest::RequestBuilder {
    r.header("Accept", "application/json")
        .header("User-Agent", cb.auth_ua)
        .header("X-Requested-With", "XMLHttpRequest")
        .header("X-Domain", cb.host)
        .header("X-Product", "SaaS")
}
