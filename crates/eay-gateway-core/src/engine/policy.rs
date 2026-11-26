//! Tool-policy arithmetic: what a subagent may inherit, MCP list merging and delegation budgets.

use super::tools::MAX_DELEGATE_DEPTH;

/// One policy at least as strict as every one of `policies`, handed to subagents so they never get
/// more than their parent: the strictest mode and approval, allow lists intersected (a pattern
/// survives only if every list has it), all denies, and the smallest subagent budget.
pub(super) fn combine_policies(policies: &[&crate::mcp::ToolPolicy]) -> crate::mcp::ToolPolicy {
    let rank_mode = |m: Option<&str>| match m {
        Some("none") => 2,
        Some("read_only") => 1,
        _ => 0,
    };
    let rank_approval = |a: Option<&str>| match a {
        Some("manual") => 2,
        Some("manual_for_writes") => 1,
        _ => 0,
    };
    let mode = policies.iter().map(|p| p.mode.as_deref()).max_by_key(|m| rank_mode(*m)).flatten().map(String::from);
    let approval = policies.iter().map(|p| p.approval.as_deref()).max_by_key(|a| rank_approval(*a)).flatten().map(String::from);
    let allows: Vec<&Vec<String>> = policies.iter().filter_map(|p| p.allow.as_ref()).collect();
    // Intersect allow lists by pattern text; patterns that differ in form are kept conservatively.
    let allow = allows.split_first().map(|(first, rest)| first.iter().filter(|a| rest.iter().all(|r| r.contains(a))).cloned().collect());
    let mut deny: Vec<String> = policies.iter().flat_map(|p| p.deny.iter().cloned()).collect();
    deny.sort();
    deny.dedup();
    let max_subagents = policies.iter().filter_map(|p| p.max_subagents).min();
    crate::mcp::ToolPolicy { mode, allow, deny, approval, max_subagents }
}

/// Request servers first, then the agent's own list when local MCP is allowed. Duplicates are dropped.
pub(super) fn merge_mcp(request: &[String], agent: &[String], allowed: bool) -> Vec<String> {
    let mut out = request.to_vec();
    if !allowed {
        return out;
    }
    for name in agent {
        let name = name.trim();
        if !name.is_empty() && !out.iter().any(|s| s == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// How many subagents this run may start. A saved agent delegates only when its own policy (or the
/// key) turns it on, and never above the parent. A generic helper with no policy of its own inherits
/// the parent's budget, so a lead can ask one worker to split the work further. Depth still caps the chain.
pub(super) fn delegation_limit(
    depth: u32,
    agent: &crate::mcp::ToolPolicy,
    key: &crate::mcp::ToolPolicy,
    inherited: Option<&crate::mcp::ToolPolicy>,
    saved_agent: bool,
) -> u32 {
    if depth >= MAX_DELEGATE_DEPTH {
        return 0;
    }
    let own = crate::mcp::subagent_budget(&[agent, key]);
    let explicit = saved_agent || agent.max_subagents.is_some() || key.max_subagents.is_some();
    match inherited.and_then(|p| p.max_subagents) {
        Some(parent) if explicit => own.min(parent),
        Some(parent) => parent,
        None => own,
    }
}

pub(super) fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::ToolPolicy;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn policy(max_subagents: Option<u32>) -> ToolPolicy {
        ToolPolicy { max_subagents, ..Default::default() }
    }

    mod combine_policies {
        use super::*;

        #[test]
        fn takes_the_strictest_mode() {
            let open = ToolPolicy::default();
            let read_only = ToolPolicy { mode: Some("read_only".into()), ..Default::default() };
            let none = ToolPolicy { mode: Some("none".into()), ..Default::default() };
            assert_eq!(combine_policies(&[&open, &read_only]).mode.as_deref(), Some("read_only"));
            assert_eq!(combine_policies(&[&read_only, &none, &open]).mode.as_deref(), Some("none"));
        }

        #[test]
        fn takes_the_strictest_approval() {
            let auto = ToolPolicy::default();
            let writes = ToolPolicy { approval: Some("manual_for_writes".into()), ..Default::default() };
            let manual = ToolPolicy { approval: Some("manual".into()), ..Default::default() };
            assert_eq!(combine_policies(&[&auto, &writes]).approval.as_deref(), Some("manual_for_writes"));
            assert_eq!(combine_policies(&[&manual, &writes]).approval.as_deref(), Some("manual"));
        }

        #[test]
        fn intersects_allow_lists() {
            let a = ToolPolicy { allow: Some(names(&["fs/read", "git/*"])), ..Default::default() };
            let b = ToolPolicy { allow: Some(names(&["fs/read", "web/fetch"])), ..Default::default() };
            assert_eq!(combine_policies(&[&a, &b]).allow, Some(names(&["fs/read"])));
        }

        #[test]
        fn leaves_allow_open_when_no_policy_sets_one() {
            assert_eq!(combine_policies(&[&ToolPolicy::default(), &ToolPolicy::default()]).allow, None);
        }

        #[test]
        fn unions_deny_lists_without_duplicates() {
            let a = ToolPolicy { deny: names(&["b", "a"]), ..Default::default() };
            let b = ToolPolicy { deny: names(&["a", "c"]), ..Default::default() };
            assert_eq!(combine_policies(&[&a, &b]).deny, names(&["a", "b", "c"]));
        }

        #[test]
        fn takes_the_smallest_subagent_budget() {
            assert_eq!(combine_policies(&[&policy(Some(5)), &policy(None), &policy(Some(2))]).max_subagents, Some(2));
        }
    }

    mod merge_mcp {
        use super::*;

        #[test]
        fn adds_agent_servers_after_the_request_ones() {
            assert_eq!(merge_mcp(&names(&["a"]), &names(&["b", "c"]), true), names(&["a", "b", "c"]));
        }

        #[test]
        fn skips_duplicates_blanks_and_pads_whitespace() {
            assert_eq!(merge_mcp(&names(&["a"]), &names(&[" a ", "  ", " b"]), true), names(&["a", "b"]));
        }

        #[test]
        fn ignores_agent_servers_when_not_allowed() {
            assert_eq!(merge_mcp(&names(&["a"]), &names(&["b"]), false), names(&["a"]));
        }
    }

    mod delegation_limit {
        use super::*;

        #[test]
        fn is_zero_at_the_depth_limit() {
            assert_eq!(delegation_limit(MAX_DELEGATE_DEPTH, &policy(Some(3)), &policy(Some(3)), None, true), 0);
        }

        #[test]
        fn a_saved_agent_without_a_budget_cannot_delegate() {
            assert_eq!(delegation_limit(0, &policy(None), &policy(None), None, true), 0);
        }

        #[test]
        fn uses_the_own_budget_when_there_is_no_parent() {
            assert_eq!(delegation_limit(0, &policy(Some(3)), &policy(None), None, true), 3);
        }

        #[test]
        fn an_explicit_budget_never_exceeds_the_parent() {
            assert_eq!(delegation_limit(1, &policy(Some(5)), &policy(None), Some(&policy(Some(2))), true), 2);
        }

        #[test]
        fn a_generic_helper_inherits_the_parent_budget() {
            assert_eq!(delegation_limit(1, &policy(None), &policy(None), Some(&policy(Some(2))), false), 2);
        }
    }

    mod clip_chars {
        use super::*;

        #[test]
        fn keeps_short_text_unchanged() {
            assert_eq!(clip_chars("hello", 5), "hello");
        }

        #[test]
        fn appends_an_ellipsis_when_clipped() {
            assert_eq!(clip_chars("hello world", 5), "hello…");
        }

        #[test]
        fn counts_characters_not_bytes() {
            assert_eq!(clip_chars("héllo wörld", 5), "héllo…");
        }
    }
}
