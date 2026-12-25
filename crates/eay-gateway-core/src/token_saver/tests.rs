#![allow(clippy::unwrap_used)]

use super::*;
use serde_json::json;

const STATUS: &str = include_str!("samples/git_status.txt");
const DIFF: &str = include_str!("samples/git_diff.txt");
const GREP: &str = include_str!("samples/grep.txt");
const FIND: &str = include_str!("samples/find.txt");
const LS: &str = include_str!("samples/ls.txt");
const LOG: &str = include_str!("samples/access_log.txt");
const CARGO_TEST: &str = include_str!("samples/cargo_test.txt");

/// The samples are what the real commands printed.
const SAMPLES: &[(&str, &str)] = &[
    ("git status", STATUS),
    ("cd /home/me/shop && git -C . diff 2>&1", DIFF),
    ("grep -rn 'Price' src", GREP),
    ("find src/oauth src/store -type f", FIND),
    ("ls -la docs", LS),
    ("tail -n 50 server.log", LOG),
    ("RUST_BACKTRACE=1 cargo test", CARGO_TEST),
];

#[test]
fn each_kind_of_output_gets_shorter_and_keeps_what_matters() {
    let keeps: &[&[&str]] = &[
        &["On branch master", "modified:   src/price.rs", "notes.md"],
        &[
            "diff --git a/src/price.rs b/src/price.rs",
            "@@ -12,6 +12,10 @@ impl Cart {",
            "+    pub fn is_empty(&self) -> bool {",
            "-        Price(self.0 * n)",
        ],
        &["[file] src/price.rs", "\n3:pub struct Price(pub u64);\n"],
        &["src/oauth/ (", "subscription.rs"],
        &["api.md\n", "../\n"],
        &["GET /nope HTTP/1.1\" 404", "more lines like this, last: 127.0.0.1"],
        &["test result: ok. 12 passed; 0 failed", "[13 lines on passing tests and build progress left out]"],
    ];
    for ((command, output), keeps) in SAMPLES.iter().zip(keeps) {
        let short = shorten(command, output).unwrap_or_else(|| panic!("{command} was not shortened"));
        assert!(short.len() < output.len() && short.ends_with(NOTE), "{command}");
        for keep in *keeps {
            assert!(short.contains(keep), "{command} lost {keep:?}:\n{short}");
        }
        assert_eq!(shorten(command, output).unwrap(), short);
        let codex = format!("Exit code: 0\nWall time: 0.1 seconds\nOutput:\n{output}");
        assert!(shorten(command, &codex).unwrap().contains("Exit code: 0"), "{command}");
    }
}

#[test]
fn other_commands_and_failed_ones_stay_as_they_are() {
    for command in [
        "cat src/price.rs",
        "sed -n 1,80p src/price.rs",
        "git show HEAD:src/price.rs",
        "git log -p",
        "git diff | cat",
        "git diff > /tmp/x",
        "git status; cat src/price.rs",
        "git diff && git status",
        "find . -name x -exec cat {} +",
        "echo $(git diff)",
        "git diff 'open",
        "",
    ] {
        for (_, output) in SAMPLES {
            assert_eq!(shorten(command, output), None, "{command}");
        }
    }
    for (command, output) in SAMPLES {
        assert_eq!(shorten(command, &format!("Exit code: 1\nOutput:\n{output}")), None, "{command}");
        assert_eq!(shorten(command, &format!("Process exited with code 101\n{output}")), None, "{command}");
        assert_eq!(shorten(command, &json!({ "output": output, "metadata": { "exit_code": 2 } }).to_string()), None, "{command}");
        // Nothing to gain.
        assert_eq!(shorten(command, &"One long line that no filter knows. ".repeat(20)), None, "{command}");
        assert_eq!(shorten(command, ""), None);
    }
    let wrapped = shorten("git status", &json!({ "output": STATUS, "metadata": { "exit_code": 0 } }).to_string()).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&wrapped).unwrap()["output"], shorten("git status", STATUS).unwrap());
}

#[test]
fn a_long_diff_is_cut_and_says_so() {
    let file = |n: usize, lines: usize| {
        format!("diff --git a/{n} b/{n}\nindex 1..2 100644\n--- a/{n}\n+++ b/{n}\n@@ -0,0 +1,{lines} @@\n{}", "+++ x\n".repeat(lines))
    };
    let one = rtk::compact_diff(&(file(1, 130) + &file(2, 1))).unwrap();
    assert!(one.contains("  ... (30 changed lines truncated)\ndiff --git a/2 b/2\n@@ -0,0 +1,1 @@\n+++ x"), "{one}");
    let many = rtk::compact_diff(&(0..9).map(|n| file(n, 90)).collect::<String>()).unwrap();
    assert!(many.lines().count() == 501 && many.ends_with("... (more changes truncated)"));
    // A merge has a marker for each parent; a binary file and a rename have no hunk.
    let merge = "commit 1\n\n    diff the words\n\ndiff --cc a\nindex 1,2..3\n--- a/a\n+++ b/a\n@@@ -1,1 -1,1 +1,2 @@@\n++both\n +one\ndiff --git a/x b/y\nrename from x\nrename to y\nBinary files a/z and b/z differ\n";
    let short = rtk::compact_diff(merge).unwrap();
    assert_eq!(short, "commit 1\n\n    diff the words\n\ndiff --cc a\n@@@ -1,1 -1,1 +1,2 @@@\n++both\n +one\ndiff --git a/x b/y\nrename from x\nrename to y\nBinary files a/z and b/z differ");
}

#[test]
fn times_are_not_paths_and_a_status_is_not_noise() {
    let log = "2026-12-25T10:11:12 a.b\n12/01/2026:10:11 x\nsrc/a.rs:7:x\nsrc/a.rs:9:y\nC:\\a.rs:3:z\n--\nsrc/a.rs-10-w";
    let short = "2026-12-25T10:11:12 a.b\n12/01/2026:10:11 x\n[file] src/a.rs\n7:x\n9:y\n[file] C:\\a.rs\n3:z\n--\nsrc/a.rs-10-w";
    assert_eq!(rtk::group_matches(log).unwrap(), short);
    let short = shorten("docker logs web", LOG).unwrap();
    assert_eq!((short.matches(" 200 ").count(), short.matches(" 404 ").count()), (4, 1), "{short}");
}

#[test]
fn passing_tests_of_other_tools_are_left_out_too() {
    let run = "=== RUN   TestAdd\n--- PASS: TestAdd (0.00s)\ntests/test_a.py ....   [ 40%]\ntests/test_a.py ..F.   [ 60%]\ntests/test_a.py::test_x PASSED   [ 70%]\ntests/test_a.py::test_y FAILED   [ 80%]\n ✓ src/a.test.ts (3 tests) 4ms\n ✗ src/b.test.ts\nE   assert 1 == 2\nok      shop    0.1s\n";
    let short = shorten("pnpm --silent test", run).unwrap();
    let kept = "tests/test_a.py ..F.   [ 60%]\ntests/test_a.py::test_y FAILED   [ 80%]\n ✗ src/b.test.ts\nE   assert 1 == 2\nok      shop    0.1s\n[5 lines";
    assert!(short.starts_with(kept), "{short}");
}

fn openai_chat() -> Value {
    json!({ "model": "m", "messages": [
        { "role": "user", "content": STATUS },
        { "role": "assistant", "tool_calls": [
            { "id": "a", "type": "function", "function": { "name": "shell", "arguments": "{\"command\":[\"bash\",\"-lc\",\"git status\"]}" } },
            { "id": "b", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\":\"git status\"}" } },
        ]},
        { "role": "tool", "tool_call_id": "a", "content": STATUS },
        { "role": "tool", "tool_call_id": "b", "content": STATUS },
        { "role": "tool", "tool_call_id": "unknown", "content": STATUS },
    ]})
}

#[test]
fn only_the_result_of_a_known_command_changes_and_later_turns_repeat_it() {
    let before = openai_chat();
    let mut body = before.clone();
    let short = shorten("git status", STATUS).unwrap();
    assert_eq!(apply(&mut body), STATUS.chars().count() - short.chars().count());
    let mut expected = before.clone();
    expected["messages"][2]["content"] = json!(short);
    assert_eq!(body, expected);
    // The next turn: the same start, byte for byte. The id "a" now belongs to another command.
    let mut next = before;
    let messages = next["messages"].as_array_mut().unwrap();
    messages.push(json!({ "role": "assistant", "tool_calls": [{ "id": "a", "function": { "arguments": "{\"command\":\"cat x\"}" } }] }));
    messages.push(json!({ "role": "tool", "tool_call_id": "a", "content": STATUS }));
    apply(&mut next);
    assert_eq!(next["messages"].as_array().unwrap()[..5], expected["messages"].as_array().unwrap()[..]);
    assert_eq!(next["messages"][6]["content"], STATUS);
    // What is short already stays short the same way.
    assert_eq!(apply(&mut body), 0);
}

#[test]
fn a_raw_body_keeps_its_spacing_and_key_order_around_a_shortened_result() {
    let old = serde_json::to_string(STATUS).unwrap();
    let result = |id: &str, more: &str| {
        format!(
            r#"{{ "content" : [ {{"text":{old}, "type":"text"}} ,{{"type":"image"}}],"type":"tool_result","tool_use_id":"{id}"{more}}}"#
        )
    };
    let body = |first: &str| {
        let (plain, error, signed) = (result("t", ""), result("t", r#","is_error":true"#), result("t", r#","signature":"s""#));
        format!(
            r#"{{"z": 1.0, "messages":[{{"role":"assistant","content":[{{"type":"tool_use","id":"t","name":"Bash","input":{{"command":"git status"}}}}]}}, {{"content":[{first},{error},{signed},{{"type":"text","text":{old}}}], "role":"user"}},{{"role":"user","content":[{plain}]}}],"a":"\u00e9"}}"#
        )
    };
    let raw = body(&result("t", ""));
    let (text, saved) = apply_raw(&raw, &serde_json::from_str(&raw).unwrap()).unwrap();
    let short = shorten("git status", STATUS).unwrap();
    assert_eq!(saved, 2 * (STATUS.chars().count() - short.chars().count()));
    let new = serde_json::to_string(&short).unwrap();
    assert_eq!(text.matches(&new).count(), 2);
    assert_eq!(text.replace(&new, &old), raw);
    assert!(apply_raw(&text, &serde_json::from_str(&text).unwrap()).is_none());
}
