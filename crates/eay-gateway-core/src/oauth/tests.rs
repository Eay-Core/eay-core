//! Cross-module unit tests for the OAuth helpers.

use super::device::device_cfg;
use super::zai::zai_data;
use super::*;
use reqwest::Client;
use serde_json::json;
use std::time::{Duration, Instant};

mod zai_data_unwrap {
    use super::*;

    #[test]
    fn success_codes_unwrap_data() {
        assert_eq!(zai_data(json!({"code":0,"data":{"a":1}}), "x").unwrap()["a"], 1);
        assert_eq!(zai_data(json!({"code":"200","data":[1]}), "x").unwrap()[0], 1);
        assert_eq!(zai_data(json!({"access_token":"t"}), "x").unwrap()["access_token"], "t");
    }

    #[test]
    fn business_errors_are_errors() {
        assert!(zai_data(json!({"code":1001,"msg":"nope"}), "x").unwrap_err().to_string().contains("nope"));
        assert!(zai_data(json!({"code":0,"success":false}), "x").is_err());
    }
}

mod new_subscription_providers {
    use super::*;

    #[test]
    fn build_chat_requests() {
        let c = Client::new();
        let body = json!({"messages":[{"role":"user","content":"hi"}]});
        let cred = json!({"access_token":"t"});
        for (p, url, kind) in [
            ("codebuddy-cn", "https://copilot.tencent.com/v2/chat/completions", "openai"),
            ("codebuddy-intl", "https://www.codebuddy.ai/v2/chat/completions", "openai"),
            ("glm-coding", "https://api.z.ai/api/anthropic/v1/messages?beta=true", "claude"),
        ] {
            let (r, k) = subscription_request(&c, p, &cred, "glm-5.2", &body).unwrap();
            let r = r.build().unwrap();
            assert_eq!(r.url().as_str(), url, "{p}");
            assert_eq!(k, kind, "{p}");
            assert!(crate::providers::find_oauth_by_id(p).is_some(), "{p}");
        }
    }

    #[test]
    fn gemini_cli_signs_the_first_tool_call_of_a_turn() {
        let body = json!({"messages":[{"role":"user","content":"hi"},{"role":"assistant","tool_calls":[
            {"id":"1","function":{"name":"x","arguments":"{}"}},{"id":"2","function":{"name":"y","arguments":"{}"}}]}]});
        let (r, _) = subscription_request(&Client::new(), "gemini-cli", &json!({"access_token":"t"}), "gemini-3-flash", &body).unwrap();
        let sent: serde_json::Value = serde_json::from_slice(r.build().unwrap().body().unwrap().as_bytes().unwrap()).unwrap();
        let parts = &sent["request"]["contents"][1]["parts"];
        assert_eq!(parts[0]["thoughtSignature"], "skip_thought_signature_validator");
        assert!(parts[1].get("thoughtSignature").is_none());
    }
}

mod extract_jwt_claims {
    use super::*;

    #[test]
    fn an_openai_auth_code_is_not_mistaken_for_a_token() {
        // Real codes look like "ac_<base64>.<base64>": long and dotted, but not a JWT.
        let code = format!("ac_{}.{}", "A".repeat(80), "B".repeat(40));
        assert!(extract_jwt_claims(&code).is_none_or(|c| !c["exp"].is_number()));
    }
}

mod parse_callback_code_or_token {
    use super::*;

    #[test]
    fn extracts_and_decodes_the_code_from_a_callback_url() {
        assert_eq!(parse_callback_code_or_token("http://localhost:1455/auth/callback?code=abc%20d&state=s1"), "abc d");
    }

    #[test]
    fn accepts_a_bare_code_param() {
        assert_eq!(parse_callback_code_or_token("code=xyz"), "xyz");
    }

    #[test]
    fn strips_a_state_fragment_and_whitespace() {
        assert_eq!(parse_callback_code_or_token("  claude-code#state-123 "), "claude-code");
    }

    #[test]
    fn passes_a_raw_token_through() {
        assert_eq!(parse_callback_code_or_token("sess-raw-token"), "sess-raw-token");
    }
}

mod device_polling {
    use super::*;

    fn manager_with_session() -> OAuthManager {
        let mgr = OAuthManager::new();
        mgr.insert_session(OAuthSession {
            id: "s".into(),
            provider: "copilot".into(),
            account_id: None,
            kind: "device".into(),
            code_verifier: None,
            device_code: Some("d".into()),
            device_id: None,
            interval: 5,
            expires_at: Instant::now() + Duration::from_secs(60),
        });
        mgr
    }

    #[test]
    fn the_first_poll_goes_through() {
        assert!(manager_with_session().poll_allowed("s"));
    }

    #[test]
    fn a_poll_inside_the_interval_is_held_back() {
        let mgr = manager_with_session();
        mgr.poll_allowed("s");
        assert!(!mgr.poll_allowed("s"));
    }

    #[test]
    fn slow_down_raises_the_interval() {
        let mgr = manager_with_session();
        mgr.slow_down("s", 15);
        assert_eq!(mgr.get_session("s").map(|s| s.interval), Some(15));
    }

    #[test]
    fn unknown_sessions_are_not_gated() {
        let mgr = manager_with_session();
        mgr.poll_allowed("s");
        mgr.remove_session("s");
        assert!(mgr.poll_allowed("s"));
    }
}

mod ag_plan {
    use super::super::antigravity::ag_plan;
    use serde_json::json;

    #[test]
    fn reads_the_paid_tier_and_is_free_without_one() {
        // A Google AI Pro account as Google reports it: `currentTier` says free.
        let plan = |d| ag_plan(&d);
        assert_eq!(plan(json!({"currentTier":{"id":"free-tier"},"paidTier":{"id":"g1-pro-tier"}})).as_deref(), Some("pro"));
        assert_eq!(plan(json!({"currentTier":{"id":"free-tier"},"paidTier":{"id":"free-tier"}})).as_deref(), Some("free"));
        assert_eq!(plan(json!({"currentTier":{"id":"free-tier"}})).as_deref(), Some("free"));
        assert_eq!(plan(json!({"error":{"code":503}})), None, "a failed call must not end a paid plan");
    }
}

mod ag_upstream_model {
    use super::*;

    #[test]
    fn listed_ids_pass_through_unchanged() {
        for id in [
            "gemini-4-hydrogen-medium",
            "gemini-4-carbon-high",
            "gemini-4-hydrogen-tiered-xhigh",
            "claude-sonnet-5-5-low",
            "gemini-3-flash",
        ] {
            assert_eq!(ag_upstream_model(id), id);
        }
    }

    #[test]
    fn gemini_3_8_flash_levels_use_the_tiered_model() {
        assert_eq!(ag_upstream_model("gemini-3.8-flash-medium"), "gemini-3.8-flash-tiered");
        assert_eq!(ag_upstream_model("gemini-3.8-flash"), "gemini-3.8-flash-tiered");
        assert_eq!(ag_upstream_model("gemini-3.8-flash-tiered"), "gemini-3.8-flash-tiered");
    }

    #[test]
    fn a_bare_family_name_defaults_to_medium() {
        assert_eq!(ag_upstream_model("gemini-4-carbon"), "gemini-4-carbon-medium");
        assert_eq!(ag_upstream_model("claude-opus-5-5"), "claude-opus-5-5-medium");
    }
}

mod kiro_model_id {
    use super::*;

    #[test]
    fn dashed_claude_versions_become_dotted() {
        assert_eq!(kiro_model_id("claude-sonnet-4-5"), "claude-sonnet-4.5");
    }

    #[test]
    fn thinking_and_agentic_suffixes_are_dropped() {
        assert_eq!(kiro_model_id("claude-opus-4.5-thinking-agentic"), "claude-opus-4.5");
    }

    #[test]
    fn other_models_pass_through() {
        assert_eq!(kiro_model_id("gpt-5.6-sol"), "gpt-5.6-sol");
    }
}

mod grok_model_and_effort {
    use super::*;

    #[test]
    fn a_level_suffix_on_grok_4_5_becomes_the_effort() {
        assert_eq!(grok_model_and_effort("grok-4.5-low"), ("grok-4.5".into(), Some("low")));
    }

    #[test]
    fn bare_grok_4_5_defaults_to_high_effort() {
        assert_eq!(grok_model_and_effort("grok-4.5"), ("grok-4.5".into(), Some("high")));
    }

    #[test]
    fn other_models_get_no_effort() {
        assert_eq!(grok_model_and_effort("grok-build"), ("grok-build".into(), None));
    }
}

mod device_cfg {
    use super::*;

    #[test]
    fn covers_standard_device_providers() {
        assert!(["kimi", "muse", "nous", "grok-cli"].iter().all(|p| device_cfg(p, "d").is_some()));
    }

    #[test]
    fn nous_requests_its_scope() {
        assert!(device_cfg("nous", "d").is_some_and(|c| c.scope.is_some()));
    }

    #[test]
    fn kilocode_uses_its_own_flow() {
        assert!(device_cfg("kilocode", "d").is_none());
    }
}
