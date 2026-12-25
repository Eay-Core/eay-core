use super::*;
use serde_json::json;

/// Feeds events in order and returns every frame produced, joined.
fn feed_all(t: &mut SseToOpenAi, events: &[Value]) -> String {
    events.iter().map(|e| t.feed(e).unwrap().concat()).collect()
}

mod openai_to_codex {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        openai_to_codex(
            &json!({"messages":[{"role":"system","content":"You are Beacon AI."},{"role":"user","content":"Hello world"}]}),
            "gpt-5.6-terra",
        )
    }

    #[test]
    fn uses_the_upstream_model_name() {
        assert_eq!(sample()["model"], "gpt-5.6-terra");
    }

    #[test]
    fn moves_system_messages_into_instructions() {
        assert_eq!(sample()["instructions"], "You are Beacon AI.");
    }

    #[test]
    fn keeps_only_non_system_turns_as_input() {
        assert_eq!(sample()["input"], json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"Hello world"}]}]));
    }
}

mod openai_to_anthropic {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        openai_to_anthropic(
            &json!({"messages":[{"role":"system","content":"System prompt"},{"role":"user","content":"Ping"}]}),
            "claude-sonnet-5-5",
        )
    }

    #[test]
    fn moves_system_messages_into_the_system_field() {
        assert_eq!(sample()["system"][0]["text"], "System prompt");
    }

    #[test]
    fn keeps_only_non_system_turns_as_messages() {
        assert_eq!(sample()["messages"].as_array().map(Vec::len), Some(1));
    }
}

mod openai_to_claude_oauth {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        openai_to_claude_oauth(
            &json!({"messages":[{"role":"system","content":"Be terse"},{"role":"user","content":"Ping"}]}),
            "claude-sonnet-5-5",
        )
    }

    #[test]
    fn leads_the_system_prompt_with_the_claude_code_identity() {
        assert_eq!(sample()["system"][0]["text"], CLAUDE_CODE_SYSTEM);
    }

    #[test]
    fn keeps_the_callers_system_prompt_after_the_identity() {
        assert_eq!(sample()["system"][1]["text"], "Be terse");
    }

    #[test]
    fn always_streams() {
        assert_eq!(sample()["stream"], true);
    }
}

mod openai_to_gemini {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_claude_gets_the_tool_call_ids() {
        let body = json!({"messages":[
            {"role":"assistant","tool_calls":[{"id":"c1","function":{"name":"ls","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"c1","content":"ok"}]});
        let ids = |model: &str| {
            let g = openai_to_gemini(&body, model, None);
            let c = &g["request"]["contents"];
            (c[0]["parts"][0]["functionCall"]["id"].clone(), c[1]["parts"][0]["functionResponse"]["id"].clone())
        };
        assert_eq!(ids("claude-sonnet-5-5-medium"), (json!("c1"), json!("c1")));
        assert_eq!(ids("gemini-4-neon-medium"), (json!(null), json!(null)));
    }

    #[test]
    fn merges_consecutive_same_role_turns() {
        let g = openai_to_gemini(
            &json!({"messages":[{"role":"user","content":"a"},{"role":"user","content":"b"}]}),
            "gemini-2.5-flash",
            Some("proj"),
        );
        assert_eq!(g["request"]["contents"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn wraps_the_request_with_the_project() {
        let g = openai_to_gemini(&json!({"messages":[]}), "gemini-2.5-flash", Some("proj"));
        assert_eq!(g["project"], "proj");
    }
}

mod antigravity_envelope {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        let mut b = openai_to_gemini(
            &json!({"max_tokens":200000,"messages":[{"role":"user","content":"a"},
            {"role":"assistant","tool_calls":[{"id":"1","function":{"name":"x","arguments":"{}"}},{"id":"2","function":{"name":"y","arguments":"{}"}}]}],
            "tools":[{"function":{"name":"my tool!","parameters":{}}}]}),
            "m",
            None,
        );
        antigravity_envelope(&mut b, "SIG");
        b
    }

    #[test]
    fn invents_a_project_when_none_is_known() {
        let b = sample();
        assert!(b["project"].as_str().is_some_and(|p| p.starts_with("useful-fuze-")), "project: {}", b["project"]);
    }

    #[test]
    fn caps_max_output_tokens_at_64k() {
        assert_eq!(sample()["request"]["generationConfig"]["maxOutputTokens"], 64000);
    }

    #[test]
    fn replaces_disallowed_characters_in_tool_names() {
        assert_eq!(sample()["request"]["tools"][0]["functionDeclarations"][0]["name"], "my_tool_");
    }

    #[test]
    fn signs_the_first_function_call_of_a_turn() {
        assert_eq!(sample()["request"]["contents"][1]["parts"][0]["thoughtSignature"], "SIG");
    }

    #[test]
    fn leaves_later_function_calls_unsigned() {
        assert!(sample()["request"]["contents"][1]["parts"][1].get("thoughtSignature").is_none());
    }
}

mod openai_to_commandcode {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        openai_to_commandcode(
            &json!({"messages":[
                {"role":"system","content":"Be brief"},
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"ls","arguments":"{\"p\":1}"}}]},
                {"role":"tool","tool_call_id":"c1","content":"ok"}
            ],"tools":[{"type":"function","function":{"name":"ls","parameters":{"type":"object"}}}]}),
            "deepseek/deepseek-v4-pro",
            "t-1",
        )
    }

    #[test]
    fn carries_the_thread_id() {
        assert_eq!(sample()["threadId"], "t-1");
    }

    #[test]
    fn moves_system_messages_into_params_system() {
        assert_eq!(sample()["params"]["system"], "Be brief");
    }

    #[test]
    fn parses_tool_call_arguments_into_objects() {
        assert_eq!(sample()["params"]["messages"][1]["content"][0]["input"]["p"], 1);
    }

    #[test]
    fn recovers_the_tool_name_for_tool_results_from_the_call_id() {
        assert_eq!(sample()["params"]["messages"][2]["content"][0]["toolName"], "ls");
    }

    #[test]
    fn converts_tools_to_input_schema() {
        assert_eq!(sample()["params"]["tools"][0]["input_schema"]["type"], "object");
    }
}

mod sse_claude {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_deltas_become_content_chunks() {
        let mut t = SseToOpenAi::new("claude", "cc/x".into());
        let out = feed_all(&mut t, &[json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}})]);
        assert!(out.contains("\"content\":\"Hi\""), "{out}");
    }

    #[test]
    fn tool_use_blocks_become_numbered_tool_calls() {
        let mut t = SseToOpenAi::new("claude", "cc/x".into());
        let out = feed_all(
            &mut t,
            &[json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"probe"}})],
        );
        assert!(out.contains("\"name\":\"probe\"") && out.contains("\"index\":0"), "{out}");
    }

    #[test]
    fn tool_use_stop_finishes_with_tool_calls_and_done() {
        let mut t = SseToOpenAi::new("claude", "cc/x".into());
        let out = feed_all(
            &mut t,
            &[
                json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"probe"}}),
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            ],
        );
        assert!(out.contains("\"finish_reason\":\"tool_calls\"") && out.ends_with("data: [DONE]\n\n"), "{out}");
    }

    #[test]
    fn end_adds_nothing_after_the_stream_finished() {
        let mut t = SseToOpenAi::new("claude", "cc/x".into());
        feed_all(&mut t, &[json!({"type":"message_stop"})]);
        assert!(t.end().is_empty());
    }

    #[test]
    fn error_events_become_errors() {
        let mut t = SseToOpenAi::new("claude", "cc/x".into());
        assert!(t.feed(&json!({"type":"error","error":{"message":"overloaded"}})).is_err());
    }
}

mod sse_codex {
    use super::*;
    use serde_json::json;

    fn finished() -> (SseToOpenAi, String) {
        super::sse_codex_finished()
    }

    #[test]
    fn records_usage_from_response_completed() {
        assert_eq!(finished().0.usage, (7, 3));
    }

    #[test]
    fn end_adds_nothing_after_response_completed() {
        assert!(finished().0.end().is_empty());
    }

    #[test]
    fn response_failed_becomes_an_error() {
        let mut t = SseToOpenAi::new("codex", "cx/gpt-5".into());
        assert!(t.feed(&json!({"type":"response.failed","response":{"error":{"message":"boom"}}})).is_err());
    }
}

mod sse_commandcode {
    use super::*;
    use serde_json::json;

    fn new() -> SseToOpenAi {
        SseToOpenAi::new("commandcode", "cmc/x".into())
    }

    #[test]
    fn text_deltas_become_content_chunks() {
        let out = feed_all(&mut new(), &[json!({"type":"text-delta","text":"Hi"})]);
        assert!(out.contains("\"content\":\"Hi\""), "{out}");
    }

    #[test]
    fn reasoning_deltas_become_reasoning_content() {
        let out = feed_all(&mut new(), &[json!({"type":"reasoning-delta","text":"hmm"})]);
        assert!(out.contains("\"reasoning_content\":\"hmm\""), "{out}");
    }

    #[test]
    fn a_tool_call_after_streamed_input_is_not_emitted_twice() {
        let mut t = new();
        feed_all(
            &mut t,
            &[json!({"type":"tool-input-start","id":"k1","toolName":"ls"}), json!({"type":"tool-input-delta","id":"k1","delta":"{}"})],
        );
        assert!(t.feed(&json!({"type":"tool-call","toolCallId":"k1","toolName":"ls","input":{}})).unwrap().is_empty());
    }

    #[test]
    fn finish_after_tool_calls_reports_tool_calls() {
        let mut t = new();
        let out = feed_all(
            &mut t,
            &[json!({"type":"tool-input-start","id":"k1","toolName":"ls"}), json!({"type":"finish","finishReason":"tool-calls"})],
        );
        assert!(out.contains("\"finish_reason\":\"tool_calls\""), "{out}");
    }

    #[test]
    fn finish_records_total_usage() {
        let mut t = new();
        feed_all(&mut t, &[json!({"type":"finish","finishReason":"stop","totalUsage":{"inputTokens":9,"outputTokens":4}})]);
        assert_eq!(t.usage, (9, 4));
    }

    #[test]
    fn error_events_carry_the_upstream_message() {
        let err = new().feed(&json!({"type":"error","error":"quota"})).unwrap_err();
        assert!(err.contains("quota"), "{err}");
    }
}

mod cached_tokens {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_cache_reads_are_counted() {
        let mut t = SseToOpenAi::new("claude", "cc/x".into());
        feed_all(&mut t, &[json!({"type":"message_start","message":{"usage":{"input_tokens":4,"cache_read_input_tokens":6}}})]);
        assert_eq!((t.usage.0, t.cached), (10, 6));
    }

    #[test]
    fn openai_cached_prompt_tokens_are_counted() {
        let mut t = SseToOpenAi::new("openai", "oa/x".into());
        feed_all(
            &mut t,
            &[json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1,"prompt_tokens_details":{"cached_tokens":7}}})],
        );
        assert_eq!(t.cached, 7);
    }

    #[test]
    fn codex_cached_input_tokens_are_counted() {
        let mut t = SseToOpenAi::new("codex", "cx/x".into());
        feed_all(
            &mut t,
            &[
                json!({"type":"response.completed","response":{"usage":{"input_tokens":9,"output_tokens":1,"input_tokens_details":{"cached_tokens":5}}}}),
            ],
        );
        assert_eq!(t.cached, 5);
    }
}

mod sse_gemini {
    use super::*;
    use serde_json::json;

    fn out() -> String {
        let mut t = SseToOpenAi::new("gemini", "gc/x".into());
        feed_all(
            &mut t,
            &[
                json!({"response":{"candidates":[{"content":{"parts":[{"text":"yo"},{"functionCall":{"name":"f","args":{}}}]},"finishReason":"STOP"}]}}),
            ],
        )
    }

    #[test]
    fn text_parts_become_content() {
        assert!(out().contains("\"content\":\"yo\""));
    }

    #[test]
    fn function_calls_become_tool_calls() {
        assert!(out().contains("\"name\":\"f\""));
    }

    #[test]
    fn stop_after_a_function_call_reports_tool_calls() {
        assert!(out().contains("\"finish_reason\":\"tool_calls\""));
    }
}

mod sse_openai_passthrough {
    use super::*;
    use serde_json::json;

    #[test]
    fn records_usage_from_the_usage_chunk() {
        let mut t = SseToOpenAi::new("openai", "oa/gpt".into());
        feed_all(&mut t, &[json!({"choices":[],"usage":{"prompt_tokens":4,"completion_tokens":2}})]);
        assert_eq!(t.usage, (4, 2));
    }

    #[test]
    fn end_appends_done_exactly_once() {
        let mut t = SseToOpenAi::new("openai", "oa/gpt".into());
        let first = t.end();
        assert_eq!((first, t.end()), (vec!["data: [DONE]\n\n".to_string()], vec![]));
    }
}

mod aggregate_sse {
    use super::*;

    fn agg() -> Value {
        aggregate_sse(&super::sse_codex_finished().1)
    }

    #[test]
    fn joins_content_deltas() {
        assert_eq!(agg()["choices"][0]["message"]["content"], "Hello");
    }

    #[test]
    fn joins_tool_call_argument_deltas() {
        assert_eq!(agg()["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"], "{}");
    }

    #[test]
    fn keeps_the_finish_reason() {
        assert_eq!(agg()["choices"][0]["finish_reason"], "tool_calls");
    }

    #[test]
    fn totals_usage() {
        assert_eq!(agg()["usage"]["total_tokens"], 10);
    }
}

/// Shared fixture: a finished Codex stream with text, one tool call and usage.
fn sse_codex_finished() -> (SseToOpenAi, String) {
    let mut t = SseToOpenAi::new("codex", "cx/gpt-5".into());
    let mut sse = t.base.start_chunk();
    sse += &feed_all(
        &mut t,
        &[
            json!({"type":"response.output_text.delta","delta":"He"}),
            json!({"type":"response.output_text.delta","delta":"llo"}),
            json!({"type":"response.output_item.added","item":{"type":"function_call","id":"i1","call_id":"c1","name":"f"}}),
            json!({"type":"response.function_call_arguments.delta","item_id":"i1","delta":"{}"}),
            json!({"type":"response.completed","response":{"usage":{"input_tokens":7,"output_tokens":3}}}),
        ],
    );
    (t, sse)
}

mod multimodal {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_translates_images_and_pdf_documents() {
        let body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "Inspect these" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAA=" } },
                    { "type": "image_url", "image_url": { "url": "https://example.com/a.jpg" } },
                    { "type": "file", "file": { "file_data": "data:application/pdf;base64,JVBER", "filename": "spec.pdf" } }
                ]
            }]
        });
        let out = openai_to_anthropic(&body, "claude-sonnet-4-5");
        let blocks = out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks[0], json!({ "type": "text", "text": "Inspect these" }));
        assert_eq!(blocks[1], json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAA=" } }));
        assert_eq!(blocks[2], json!({ "type": "image", "source": { "type": "url", "url": "https://example.com/a.jpg" } }));
        assert_eq!(
            blocks[3],
            json!({ "type": "document", "source": { "type": "base64", "media_type": "application/pdf", "data": "JVBER" },
                "cache_control": { "type": "ephemeral" } })
        );
    }

    #[test]
    fn gemini_translates_image_video_audio_and_document() {
        let body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "Analyze" },
                    { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,IMG" } },
                    { "type": "video_url", "video_url": { "url": "https://example.com/clip.mp4" } },
                    { "type": "input_audio", "input_audio": { "data": "AUD", "format": "wav" } },
                    { "type": "file", "file": { "file_data": "RAWPDF", "filename": "report.pdf" } }
                ]
            }]
        });
        let out = openai_to_gemini(&body, "gemini-2.5-pro", Some("p1"));
        let parts = out["request"]["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0], json!({ "text": "Analyze" }));
        assert_eq!(parts[1], json!({ "inlineData": { "mimeType": "image/jpeg", "data": "IMG" } }));
        assert_eq!(parts[2], json!({ "fileData": { "mimeType": "video/mp4", "fileUri": "https://example.com/clip.mp4" } }));
        assert_eq!(parts[3], json!({ "inlineData": { "mimeType": "audio/wav", "data": "AUD" } }));
        assert_eq!(parts[4], json!({ "inlineData": { "mimeType": "application/pdf", "data": "RAWPDF" } }));
    }

    #[test]
    fn codex_translates_images_and_files() {
        let body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "Check" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,XYZ", "detail": "high" } },
                    { "type": "file", "file": { "file_data": "data:application/pdf;base64,PDF", "filename": "a.pdf" } }
                ]
            }]
        });
        let out = openai_to_codex(&body, "gpt-5");
        let content = out["input"][0]["content"].as_array().unwrap();
        assert_eq!(content[0], json!({ "type": "input_text", "text": "Check" }));
        assert_eq!(content[1], json!({ "type": "input_image", "image_url": "data:image/png;base64,XYZ", "detail": "high" }));
        assert_eq!(content[2], json!({ "type": "input_file", "file_data": "data:application/pdf;base64,PDF", "filename": "a.pdf" }));
    }

    #[test]
    fn decodes_text_documents_inline_while_keeping_pdfs_binary() {
        use base64::Engine as _;
        let code_b64 = base64::engine::general_purpose::STANDARD.encode("fn main() {}\n");
        let mut body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "file", "file": { "file_data": format!("data:text/plain;base64,{code_b64}"), "filename": "main.rs" } },
                    { "type": "file", "file": { "file_data": "data:application/pdf;base64,JVBER", "filename": "doc.pdf" } }
                ]
            }]
        });
        normalize_text_documents(&mut body);
        let parts = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert!(parts[0]["text"].as_str().unwrap().contains("fn main() {}"));
        assert_eq!(parts[1]["type"], "file");

        let req = detect_media_requirements(&body);
        assert!(req.has_document);
        assert!(!req.has_image);
    }

    #[test]
    fn text_only_file_leaves_no_binary_media_requirement() {
        use base64::Engine as _;
        let txt_b64 = base64::engine::general_purpose::STANDARD.encode("hello world");
        let mut body = json!({
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "file", "file": { "file_data": txt_b64, "filename": "notes.md" } }
                ]
            }]
        });
        normalize_text_documents(&mut body);
        assert!(!detect_media_requirements(&body).any());
    }
}

mod anthropic_native {
    use super::*;

    #[test]
    fn converts_request_with_system_image_and_tool_result() {
        let req = json!({
            "model": "claude-sonnet-4-5",
            "system": "Be concise.",
            "max_tokens": 1024,
            "messages": [
                { "role": "user", "content": [
                    { "type": "text", "text": "See image" },
                    { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAA=" } }
                ]},
                { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "tu_1", "name": "ls", "input": { "path": "." } }
                ]},
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "tu_1", "content": "main.rs" }
                ]}
            ]
        });
        let oa = anthropic_to_openai(&req);
        let msgs = oa["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["content"][1]["image_url"]["url"], "data:image/png;base64,AAA=");
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "ls");
        assert_eq!(msgs[3], json!({ "role": "tool", "tool_call_id": "tu_1", "content": "main.rs" }));
    }

    #[test]
    fn converts_openai_completion_to_anthropic_message() {
        let oa = json!({
            "id": "chatcmpl-1",
            "model": "oa/gpt-4o",
            "choices": [{ "message": { "role": "assistant", "content": "Hi!" }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 12, "completion_tokens": 3 }
        });
        let ant = openai_completion_to_anthropic(&oa, "claude-sonnet-4-5");
        assert_eq!(ant["type"], "message");
        assert_eq!(ant["stop_reason"], "end_turn");
        assert_eq!(ant["content"][0], json!({ "type": "text", "text": "Hi!" }));
        assert_eq!(ant["usage"]["input_tokens"], 12);
        assert_eq!(ant["usage"]["output_tokens"], 3);
    }

    /// The events of a translated stream that ends with `[DONE]`.
    fn events(chunks: &[Value]) -> Vec<Value> {
        let sse: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
        let out = OpenAiToAnthropicSse::new("m".into()).feed_sse_chunk(&(sse + "data: [DONE]\n\n"));
        out.lines().filter_map(|l| l.strip_prefix("data: ")).map(|d| serde_json::from_str(d).unwrap()).collect()
    }

    #[test]
    fn a_translated_stream_reports_usage_that_follows_the_finish_reason() {
        let text = json!({ "choices": [{ "delta": { "content": "Hi" } }] });
        let stop = json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] });
        let usage = json!({ "choices": [], "usage": { "prompt_tokens": 12, "completion_tokens": 3, "prompt_tokens_details": { "cached_tokens": 5 } } });
        let with_usage = events(&[text.clone(), stop.clone(), usage]);
        let [.., delta, end] = &with_usage[..] else { panic!("{with_usage:?}") };
        assert_eq!((&delta["delta"]["stop_reason"], &end["type"]), (&json!("max_tokens"), &json!("message_stop")));
        assert_eq!(
            delta["usage"],
            json!({ "input_tokens": 7, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 5, "output_tokens": 3 })
        );
        assert_eq!(events(&[text.clone(), stop.clone()]).len(), with_usage.len(), "the end is sent once, also without usage");

        let mut broken = OpenAiToAnthropicSse::new("m".into());
        broken.feed_sse_chunk(&format!("data: {text}\n\n"));
        assert_eq!(broken.finish_answered(), None, "half an answer stays an error");
        broken.feed_sse_chunk(&format!("data: {stop}\n\n"));
        assert!(broken.finish_answered().unwrap().contains("message_stop"));
    }

    #[test]
    fn claude_usage_survives_the_way_through_the_openai_format() {
        let mut tr = SseToOpenAi::new("claude", "cc/m".into());
        let usage = json!({ "input_tokens": 2, "cache_read_input_tokens": 200, "cache_creation_input_tokens": 30, "output_tokens": 1 });
        let frames: String = [
            json!({ "type": "message_start", "message": { "usage": usage } }),
            json!({ "type": "content_block_delta", "delta": { "type": "text_delta", "text": "Hi" } }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 7 } }),
        ]
        .iter()
        .flat_map(|ev| tr.feed(ev).unwrap())
        .collect();
        let expected = json!({ "input_tokens": 2, "cache_read_input_tokens": 200, "cache_creation_input_tokens": 30, "output_tokens": 7 });
        assert!(OpenAiToAnthropicSse::new("m".into()).feed_sse_chunk(&frames).contains(&format!("\"usage\":{expected}")));
        let whole = aggregate_sse(&frames);
        assert_eq!((&whole["usage"]["prompt_tokens"], &whole["usage"]["total_tokens"]), (&json!(232), &json!(239)));
        assert_eq!(openai_completion_to_anthropic(&whole, "m")["usage"], expected);
    }

    #[test]
    fn converts_openai_sse_to_anthropic_sse() {
        let mut conv = OpenAiToAnthropicSse::new("claude-sonnet-4-5".into());
        let out = conv.feed_sse_chunk(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        );
        assert!(out.contains("event: message_start"));
        assert!(out.contains("event: content_block_delta"));
        assert!(out.contains("\"text\":\"Hel\""));
        assert!(out.contains("event: message_stop"));
    }
}

mod responses_native {
    use super::*;

    #[test]
    fn converts_responses_request_and_completion_roundtrip() {
        let req = json!({
            "model": "auto",
            "instructions": "Be brief.",
            "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "Hello" }] }],
            "max_output_tokens": 500
        });
        let oa = responses_to_openai(&req);
        assert_eq!(oa["messages"][0], json!({ "role": "system", "content": "Be brief." }));
        assert_eq!(oa["messages"][1]["content"][0]["text"], "Hello");
        assert_eq!(oa["max_tokens"], 500);

        let oa_resp = json!({
            "model": "oa/gpt-4o",
            "choices": [{ "message": { "role": "assistant", "content": "World" } }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6 }
        });
        let resp = openai_completion_to_responses(&oa_resp, "auto");
        assert_eq!(resp["object"], "response");
        assert_eq!(resp["output"][0]["content"][0]["text"], "World");
        assert_eq!(resp["usage"]["total_tokens"], 6);
    }
}

mod openai_to_responses_sse {
    use super::super::OpenAiToResponsesSse;
    use serde_json::{json, Value};

    fn events(out: &str) -> Vec<Value> {
        out.lines().filter_map(|l| l.strip_prefix("data: ")).map(|d| serde_json::from_str(d).unwrap()).collect()
    }
    fn chunk(v: Value) -> String {
        format!("data: {v}\n\n")
    }

    #[test]
    fn streams_text_as_output_text_deltas_and_completes() {
        let mut c = OpenAiToResponsesSse::new("auto".into());
        let mut out = c.feed_sse_chunk(&chunk(json!({"choices":[{"delta":{"content":"Hel"}}]})));
        out += &c.feed_sse_chunk(&chunk(json!({"choices":[{"delta":{"content":"lo"}}]})));
        out += &c.feed_sse_chunk(&chunk(json!({"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":2}})));
        out += &c.feed_sse_chunk("data: [DONE]\n\n");
        let ev = events(&out);
        let types: Vec<&str> = ev.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(types[0], "response.created");
        assert_eq!(
            ev.iter().filter(|e| e["type"] == "response.output_text.delta").map(|e| e["delta"].as_str().unwrap()).collect::<String>(),
            "Hello"
        );
        let done = ev.last().unwrap();
        assert_eq!(done["type"], "response.completed");
        assert_eq!(done["response"]["output"][0]["content"][0]["text"], "Hello");
        assert_eq!(done["response"]["usage"]["total_tokens"], 5);
        // sequence numbers strictly increase
        assert!(ev.windows(2).all(|w| w[0]["sequence_number"].as_u64() < w[1]["sequence_number"].as_u64()));
    }

    #[test]
    fn streams_tool_calls_as_function_call_items() {
        let mut c = OpenAiToResponsesSse::new("auto".into());
        let mut out = c.feed_sse_chunk(&chunk(
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"shell","arguments":"{\"cmd\":"}}]}}]}),
        ));
        out += &c.feed_sse_chunk(&chunk(
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"ls\"}"}}]},"finish_reason":"tool_calls"}]}),
        ));
        out += &c.finish();
        let ev = events(&out);
        let added = ev.iter().find(|e| e["type"] == "response.output_item.added").unwrap();
        assert_eq!(added["item"]["type"], "function_call");
        assert_eq!(added["item"]["name"], "shell");
        let item = &ev.last().unwrap()["response"]["output"][0];
        assert_eq!(item["call_id"], "call_1");
        assert_eq!(item["arguments"], "{\"cmd\":\"ls\"}");
    }

    #[test]
    fn finishing_twice_emits_completed_once() {
        let mut c = OpenAiToResponsesSse::new("m".into());
        let out = c.feed_sse_chunk("data: [DONE]\n\n") + &c.finish();
        assert_eq!(events(&out).iter().filter(|e| e["type"] == "response.completed").count(), 1);
    }
}

mod responses_request_to_openai {
    use super::super::responses_to_openai;
    use serde_json::json;

    #[test]
    fn carries_function_tools_and_drops_builtins() {
        let out = responses_to_openai(&json!({
            "model": "auto", "input": "hi", "tool_choice": { "type": "function", "name": "shell" },
            "tools": [
                { "type": "function", "name": "shell", "description": "run", "parameters": { "type": "object", "properties": { "cmd": { "type": "string" } } } },
                { "type": "web_search" }
            ]
        }));
        assert_eq!(out["tools"].as_array().unwrap().len(), 1);
        assert_eq!(out["tools"][0]["function"]["name"], "shell");
        assert_eq!(out["tools"][0]["function"]["parameters"]["properties"]["cmd"]["type"], "string");
        assert_eq!(out["tool_choice"]["function"]["name"], "shell");
    }

    #[test]
    fn replays_a_tool_round_trip_from_the_input_history() {
        let out = responses_to_openai(&json!({ "model": "auto", "input": [
            { "role": "user", "content": "list files" },
            { "type": "reasoning", "summary": [] },
            { "type": "function_call", "call_id": "c1", "name": "shell", "arguments": "{\"cmd\":\"ls\"}" },
            { "type": "function_call", "call_id": "c2", "name": "shell", "arguments": "{\"cmd\":\"pwd\"}" },
            { "type": "function_call_output", "call_id": "c1", "output": "a.txt" },
            { "type": "function_call_output", "call_id": "c2", "output": "/tmp" }
        ]}));
        let m = out["messages"].as_array().unwrap();
        assert_eq!(m.len(), 4, "{out}");
        assert_eq!(m[1]["role"], "assistant");
        assert_eq!(m[1]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(m[1]["tool_calls"][1]["id"], "c2");
        assert_eq!(m[2]["role"], "tool");
        assert_eq!(m[2]["tool_call_id"], "c1");
    }
}

mod thinking {
    use super::super::{
        aggregate_sse, anthropic_to_openai, budget_to_effort, drop_stale_thinking, openai_completion_to_anthropic, openai_to_anthropic,
        openai_to_codex, openai_to_gemini, responses_to_openai, strip_gateway_fields, OpenAiToAnthropicSse, SseToOpenAi,
    };
    use serde_json::{json, Value};

    #[test]
    fn claude_code_thinking_becomes_an_effort_and_returns_to_claude_unchanged() {
        let oa = anthropic_to_openai(&json!({
            "model": "claude-haiku-4-5", "max_tokens": 8000, "temperature": 0.3,
            "thinking": { "type": "enabled", "budget_tokens": 31999 },
            "messages": [{ "role": "user", "content": "hi" }]
        }));
        assert_eq!(oa["reasoning_effort"], "high");
        let back = openai_to_anthropic(&oa, "claude-haiku-4-5");
        assert_eq!(back["thinking"], json!({ "type": "enabled", "budget_tokens": 31999 }));
        assert!(back["max_tokens"].as_u64().unwrap() > 31999, "max_tokens must exceed the budget");
        assert!(back.get("temperature").is_none(), "temperature is not allowed with thinking");
    }

    #[test]
    fn newer_claude_models_get_adaptive_thinking_and_no_temperature() {
        let body = json!({ "reasoning_effort": "minimal", "temperature": 0.3, "messages": [{ "role": "user", "content": "x" }] });
        for model in ["claude-opus-4-7", "claude-sonnet-5-6", "claude-haiku-5.5", "anthropic/claude-fable-5-2", "claude-sonnet-latest"] {
            let out = openai_to_anthropic(&body, model);
            assert_eq!(out["thinking"], json!({ "type": "adaptive", "display": "summarized" }), "{model}");
            assert_eq!(out["output_config"]["effort"], "low", "{model}");
            assert!(out.get("temperature").is_none(), "{model}");
        }
        for model in
            ["claude-opus-4-20250514", "claude-opus-4-6", "claude-haiku-4-5-20251001", "claude-3-7-sonnet-20250219", "MiniMax-M2.5"]
        {
            assert_eq!(openai_to_anthropic(&body, model)["thinking"]["type"], "enabled", "{model}");
        }
        let plain = openai_to_anthropic(&json!({ "temperature": 0.3, "messages": [] }), "claude-opus-5-6");
        assert!(plain.get("temperature").is_none() && plain.get("thinking").is_none());
    }

    #[test]
    fn a_claude_effort_survives_the_gateway_but_other_upstreams_get_a_known_one() {
        let ask = |b: Value| anthropic_to_openai(&b);
        let mut oa = ask(json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": "xhigh" }, "messages": [] }));
        assert_eq!(oa["reasoning_effort"], "high");
        assert_eq!(openai_to_anthropic(&oa, "claude-opus-5-6")["output_config"]["effort"], "xhigh");
        strip_gateway_fields(&mut oa);
        assert!(oa.get("claude_effort").is_none());
        assert_eq!(ask(json!({ "output_config": { "effort": "low" }, "messages": [] }))["reasoning_effort"], "low");
        let off = ask(json!({ "thinking": { "type": "disabled" }, "output_config": { "effort": "low" }, "messages": [] }));
        assert!(off.get("reasoning_effort").is_none());
    }

    #[test]
    fn replayed_thinking_asks_claude_to_drop_stale_blocks() {
        let replay = json!({ "messages": [{ "role": "assistant", "content": "a",
            "thinking_blocks": [{ "type": "thinking", "thinking": "", "signature": "SIG" }] }] });
        let mut out = openai_to_anthropic(&replay, "claude-opus-5-6");
        assert!(drop_stale_thinking(&mut out));
        assert_eq!(out["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block");
        assert!(!drop_stale_thinking(&mut openai_to_anthropic(&replay, "claude-haiku-4-5")));
        assert!(!drop_stale_thinking(&mut openai_to_anthropic(&json!({ "reasoning_effort": "low", "messages": [] }), "claude-opus-5-6")));
    }

    #[test]
    fn each_signed_thinking_block_stays_separate() {
        let chunk = |d: Value| format!("data: {}\n\n", json!({ "choices": [{ "delta": d }] }));
        let frames = [
            json!({ "reasoning_content": "one" }),
            json!({ "thinking_signature": "S1" }),
            json!({ "thinking_signature": "S2" }),
            json!({ "content": "ok" }),
        ]
        .map(chunk)
        .concat();
        let expected = json!([{ "type": "thinking", "thinking": "one", "signature": "S1" }, { "type": "thinking", "thinking": "", "signature": "S2" }]);
        assert_eq!(aggregate_sse(&frames)["choices"][0]["message"]["thinking_blocks"], expected);
        let events = OpenAiToAnthropicSse::new("m".into()).feed_sse_chunk(&frames);
        let parsed: Vec<Value> =
            events.lines().filter_map(|l| l.strip_prefix("data: ")).map(|d| serde_json::from_str(d).unwrap()).collect();
        let signed: Vec<_> = parsed.iter().filter(|e| e["delta"]["type"] == "signature_delta").map(|e| e["index"].as_u64()).collect();
        assert_eq!(signed, [Some(0), Some(1)]);
        assert_eq!(parsed.iter().filter(|e| e["type"] == "content_block_stop").count(), 2, "both are closed, the text is still open");
    }

    #[test]
    fn gemini_3_and_later_get_a_thinking_level() {
        let config = |model: &str| {
            let b = openai_to_gemini(&json!({ "reasoning_effort": "medium", "messages": [] }), model, None);
            b["request"]["generationConfig"]["thinkingConfig"].clone()
        };
        for model in ["gemini-3-flash", "gemini-4-carbon", "gemini-helium"] {
            assert_eq!(config(model), json!({ "thinkingLevel": "MEDIUM", "includeThoughts": true }), "{model}");
        }
        assert_eq!(config("gemini-2.5-flash"), json!({ "thinkingBudget": 10_000, "includeThoughts": true }));
    }

    #[test]
    fn an_openai_effort_turns_on_claude_thinking() {
        let out = openai_to_anthropic(&json!({ "reasoning_effort": "low", "messages": [{ "role": "user", "content": "x" }] }), "m");
        assert_eq!(out["thinking"]["budget_tokens"], 4096);
        assert!(openai_to_anthropic(&json!({ "messages": [] }), "m").get("thinking").is_none());
        assert_eq!(budget_to_effort(1024), "minimal");
    }

    #[test]
    fn unsigned_reasoning_of_another_model_is_not_sent_to_claude() {
        let body = json!({ "messages": [
            { "role": "user", "content": "q" },
            { "role": "assistant", "content": "a", "thinking_blocks": [
                { "type": "thinking", "thinking": "other model", "signature": "" },
                { "type": "thinking", "thinking": "claude", "signature": "SIG" },
                { "type": "redacted_thinking", "data": "D" }] },
            { "role": "assistant", "content": "", "thinking_blocks": [{ "type": "thinking", "thinking": "only this" }] },
            { "role": "user", "content": "q2" }] });
        let out = openai_to_anthropic(&body, "claude-sonnet-5-5");
        let kinds: Vec<_> = out["messages"][1]["content"].as_array().unwrap().iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["thinking", "redacted_thinking", "text"]);
        assert_eq!(out["messages"].as_array().unwrap().len(), 3, "a turn left without content is dropped");
        // Other upstreams with this format do not check signatures.
        assert_eq!(openai_to_anthropic(&body, "MiniMax-M3")["messages"][1]["content"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn signed_thinking_blocks_survive_a_tool_round_trip() {
        let sig_block = json!({ "type": "thinking", "thinking": "plan", "signature": "SIG" });
        let oa = anthropic_to_openai(&json!({ "messages": [
            { "role": "user", "content": "go" },
            { "role": "assistant", "content": [sig_block, { "type": "redacted_thinking", "data": "R" },
                { "type": "tool_use", "id": "t1", "name": "ls", "input": {} }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "a.txt" }] }
        ]}));
        let back = openai_to_anthropic(&oa, "m");
        let blocks = back["messages"][1]["content"].as_array().unwrap();
        assert_eq!(blocks[0], sig_block, "thinking must come first and unchanged");
        assert_eq!(blocks[1]["type"], "redacted_thinking");
        assert_eq!(blocks[2]["type"], "tool_use");
    }

    #[test]
    fn claude_thinking_stream_reaches_openai_clients_and_folds_into_a_reply() {
        let mut tr = SseToOpenAi::new("claude", "m".into());
        let mut frames = String::new();
        for ev in [
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Let me think" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "SIG" } }),
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "text_delta", "text": "Answer" } }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 5 } }),
        ] {
            frames.push_str(&tr.feed(&ev).unwrap().concat());
        }
        let reply = aggregate_sse(&frames);
        let msg = &reply["choices"][0]["message"];
        assert_eq!(msg["content"], "Answer");
        assert_eq!(msg["reasoning_content"], "Let me think");
        assert_eq!(msg["thinking_blocks"][0], json!({ "type": "thinking", "thinking": "Let me think", "signature": "SIG" }));
        // And back to an Anthropic client as a real thinking block.
        let ant = openai_completion_to_anthropic(&reply, "m");
        assert_eq!(ant["content"][0]["type"], "thinking");
        assert_eq!(ant["content"][1]["text"], "Answer");
    }

    #[test]
    fn anthropic_stream_has_one_index_per_block_in_order() {
        let mut enc = OpenAiToAnthropicSse::new("m".into());
        let chunk = |d: Value, f: Option<&str>| format!("data: {}\n\n", json!({ "choices": [{ "delta": d, "finish_reason": f }] }));
        let mut out = enc.feed_sse_chunk(&chunk(json!({ "reasoning_content": "hmm" }), None));
        out += &enc.feed_sse_chunk(&chunk(json!({ "thinking_signature": "SIG" }), None));
        out += &enc.feed_sse_chunk(&chunk(json!({ "content": "ok" }), None));
        out += &enc.feed_sse_chunk(&chunk(
            json!({ "tool_calls": [{ "index": 0, "id": "t", "function": { "name": "ls", "arguments": "{}" } }] }),
            Some("tool_calls"),
        ));
        let ev: Vec<Value> = out.lines().filter_map(|l| l.strip_prefix("data: ")).map(|d| serde_json::from_str(d).unwrap()).collect();
        let starts: Vec<(u64, &str)> = ev
            .iter()
            .filter(|e| e["type"] == "content_block_start")
            .map(|e| (e["index"].as_u64().unwrap(), e["content_block"]["type"].as_str().unwrap()))
            .collect();
        assert_eq!(starts, [(0, "thinking"), (1, "text"), (2, "tool_use")]);
        let text_delta = ev.iter().find(|e| e["delta"]["type"] == "text_delta").unwrap();
        assert_eq!(text_delta["index"], 1, "text deltas must use the text block's own index");
        let sig = ev.iter().find(|e| e["delta"]["type"] == "signature_delta").unwrap();
        assert_eq!(sig["index"], 0);
        assert_eq!(ev.iter().filter(|e| e["type"] == "content_block_stop").count(), 3);
    }

    #[test]
    fn codex_and_gemini_get_the_effort_and_codex_cli_effort_is_kept() {
        let req = json!({ "reasoning_effort": "high", "messages": [{ "role": "user", "content": "x" }] });
        assert_eq!(openai_to_codex(&req, "gpt")["reasoning"]["effort"], "high");
        let g = openai_to_gemini(&req, "gemini", None);
        let cfg = &g["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(cfg["includeThoughts"], true);
        assert!(cfg["thinkingBudget"].as_u64().unwrap() > 0);
        let from_codex_cli = responses_to_openai(&json!({ "model": "auto", "input": "x", "reasoning": { "effort": "medium" } }));
        assert_eq!(from_codex_cli["reasoning_effort"], "medium");
    }

    #[test]
    fn gemini_thoughts_become_reasoning_not_answer_text() {
        let mut tr = SseToOpenAi::new("gemini", "m".into());
        let out = tr
            .feed(
                &json!({ "candidates": [{ "content": { "parts": [{ "text": "thinking...", "thought": true }, { "text": "answer" }] } }] }),
            )
            .unwrap()
            .concat();
        let reply = aggregate_sse(&out);
        assert_eq!(reply["choices"][0]["message"]["content"], "answer");
        assert_eq!(reply["choices"][0]["message"]["reasoning_content"], "thinking...");
    }

    #[test]
    fn gateway_only_fields_are_removed_for_plain_openai_upstreams() {
        let mut b = json!({ "thinking_budget_tokens": 1, "reasoning_effort": "low",
            "messages": [{ "role": "assistant", "content": "x", "thinking_blocks": [], "reasoning_content": "r" }] });
        strip_gateway_fields(&mut b);
        assert!(b.get("thinking_budget_tokens").is_none());
        assert_eq!(b["reasoning_effort"], "low");
        assert!(b["messages"][0].get("thinking_blocks").is_none());
        assert_eq!(b["messages"][0]["reasoning_content"], "r", "client fields like DeepSeek's are kept");
    }
}

mod sse_zed {
    use super::*;
    use serde_json::json;

    #[test]
    fn unwraps_event_envelopes_into_the_inner_format() {
        let mut t = SseToOpenAi::new("zed-claude", "zed/x".into());
        assert!(t.is_ndjson());
        let out = feed_all(&mut t, &[json!({"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}})]);
        assert!(out.contains("\"content\":\"Hi\""), "{out}");
    }

    #[test]
    fn stream_ended_status_finishes_and_failed_status_errors() {
        let mut t = SseToOpenAi::new("zed-codex", "zed/x".into());
        assert!(feed_all(&mut t, &[json!({"status":"stream_ended"})]).contains("[DONE]"));
        let mut t = SseToOpenAi::new("zed-gemini", "zed/x".into());
        assert!(t.feed(&json!({"status":{"failed":{"message":"trial blocked"}}})).unwrap_err().contains("trial blocked"));
    }
}

mod sse_trae {
    use super::*;
    use serde_json::json;

    #[test]
    fn plan_items_stream_new_text_and_done_finishes() {
        let mut t = SseToOpenAi::new("trae", "trae/x".into());
        let out = feed_all(
            &mut t,
            &[
                json!({"_event":"plan_item","id":"p","thought":"Hi"}),
                json!({"_event":"plan_item","id":"p","thought":"Hi there"}),
                json!({"_event":"token_usage","prompt_tokens":3,"completion_tokens":2}),
                json!({"_event":"done"}),
            ],
        );
        assert!(out.contains("\"content\":\"Hi\"") && out.contains("\"content\":\" there\"") && out.contains("[DONE]"), "{out}");
        assert_eq!(t.usage, (3, 2));
        assert!(t.feed(&json!({"_event":"error","code":"4001","message":"quota"})).unwrap_err().contains("quota"));
    }
}

mod anthropic_sse {
    use super::super::OpenAiToAnthropicSse;
    use serde_json::{json, Value};

    #[test]
    fn blocks_never_overlap_when_a_second_round_thinks_after_text() {
        let mut t = OpenAiToAnthropicSse::new("m".into());
        let out: String = [json!({ "content": "a" }), json!({ "reasoning_content": "hm" }), json!({ "content": "b" })]
            .iter()
            .map(|d| t.feed_sse_chunk(&format!("data: {}\n\n", json!({ "choices": [{ "delta": d }] }))))
            .collect::<String>()
            + &t.feed_sse_chunk("data: [DONE]\n\n");
        let events: Vec<Value> = out.lines().filter_map(|l| l.strip_prefix("data: ")).map(|d| serde_json::from_str(d).unwrap()).collect();
        let blocks: Vec<(&str, u64)> = events
            .iter()
            .filter(|e| matches!(e["type"].as_str(), Some("content_block_start" | "content_block_stop")))
            .map(|e| (e["type"].as_str().unwrap().trim_start_matches("content_block_"), e["index"].as_u64().unwrap()))
            .collect();
        assert_eq!(blocks, [("start", 0), ("stop", 0), ("start", 1), ("stop", 1), ("start", 2), ("stop", 2)]);
    }
}

mod cache_control {
    use super::super::*;
    use serde_json::{json, Value};

    /// Every `cache_control` in a request, in order, with where it sits.
    fn markers(v: &Value, at: &str, out: &mut Vec<(String, Value)>) {
        match v {
            Value::Object(o) => {
                for (k, v) in o {
                    if k == "cache_control" {
                        out.push((at.to_string(), v.clone()));
                    } else {
                        markers(v, &format!("{at}/{k}"), out);
                    }
                }
            }
            Value::Array(a) => a.iter().enumerate().for_each(|(i, v)| markers(v, &format!("{at}/{i}"), out)),
            _ => {}
        }
    }

    fn found(v: &Value) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        markers(v, "", &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn claude_code_request() -> Value {
        let hour = json!({ "type": "ephemeral", "ttl": "1h" });
        let short = json!({ "type": "ephemeral" });
        json!({
            "model": "claude-sonnet-5-5",
            "system": [{ "type": "text", "text": "intro" }, { "type": "text", "text": "rules", "cache_control": hour }],
            "tools": [{ "name": "a", "input_schema": {} }, { "name": "b", "input_schema": {}, "cache_control": hour }],
            "messages": [
                { "role": "user", "content": "go" },
                { "role": "assistant", "content": [{ "type": "tool_use", "id": "t1", "name": "a", "input": {}, "cache_control": short }] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "t1", "content": "out" },
                    { "type": "text", "text": "next", "cache_control": short }
                ] }
            ]
        })
    }

    #[test]
    fn client_markers_reach_claude_unchanged_on_api_key_and_oauth() {
        let oa = anthropic_to_openai(&claude_code_request());
        assert_eq!(oa["messages"][0]["content"], "intro\n\nrules", "other upstreams still read plain text");
        let (hour, short) = (json!({ "type": "ephemeral", "ttl": "1h" }), json!({ "type": "ephemeral" }));
        for (out, system) in
            [(openai_to_anthropic(&oa, "claude-sonnet-5-5"), "/system/1"), (openai_to_claude_oauth(&oa, "claude-sonnet-5-5"), "/system/2")]
        {
            let expected = [("/messages/1/content/0", &short), ("/messages/3/content/0", &short), (system, &hour), ("/tools/1", &hour)];
            assert_eq!(found(&out), expected.map(|(at, m)| (at.to_string(), m.clone())), "{out}");
        }
    }

    #[test]
    fn a_marker_on_or_inside_a_tool_result_is_kept() {
        let mark = json!({ "type": "ephemeral" });
        for result in [
            json!({ "type": "tool_result", "tool_use_id": "t", "content": "x", "cache_control": mark }),
            json!({ "type": "tool_result", "tool_use_id": "t", "content": [{ "type": "text", "text": "x", "cache_control": mark }] }),
        ] {
            let oa = anthropic_to_openai(&json!({ "messages": [{ "role": "user", "content": [result] }] }));
            assert_eq!(found(&openai_to_anthropic(&oa, "claude-x")), [("/messages/0/content/0".to_string(), mark.clone())]);
        }
    }

    #[test]
    fn requests_without_markers_get_at_most_four_on_the_stable_prefix() {
        let body = json!({
            "tools": [{ "type": "function", "function": { "name": "a" } }, { "type": "function", "function": { "name": "b" } }],
            "messages": [
                { "role": "system", "content": "s1" }, { "role": "system", "content": "s2" },
                { "role": "user", "content": "one" },
                { "role": "assistant", "content": "", "tool_calls": [{ "id": "c1", "function": { "name": "a", "arguments": "{}" } }] },
                { "role": "tool", "tool_call_id": "c1", "content": "r1" }
            ]
        });
        let at = |v: &Value| found(v).into_iter().map(|(at, _)| at).collect::<Vec<_>>();
        assert_eq!(
            at(&openai_to_anthropic(&body, "claude-sonnet-5-5")),
            ["/messages/0/content/0", "/messages/2/content/0", "/system/0", "/tools/1"]
        );
        assert_eq!(
            at(&openai_to_claude_oauth(&body, "claude-sonnet-5-5")),
            ["/messages/0/content/0", "/messages/2/content/0", "/system/1", "/tools/1"]
        );
        // Claude rejects a breakpoint on an empty text block.
        assert!(found(&openai_to_anthropic(&json!({ "messages": [{ "role": "user", "content": "" }] }), "claude-x")).is_empty());
        assert!(openai_to_anthropic(&json!({ "messages": [] }), "claude-x").get("system").is_none());
    }

    #[test]
    fn other_upstreams_never_receive_markers() {
        let mut oa = anthropic_to_openai(&claude_code_request());
        let sent = [
            openai_to_anthropic(&oa, "MiniMax-M2.5"),
            openai_to_codex(&oa, "gpt-5.5"),
            openai_to_gemini(&oa, "gemini-3-pro", None),
            openai_to_commandcode(&oa, "m", "t"),
            crate::kiro::openai_to_kiro(&oa, "m", "c", None),
        ];
        strip_gateway_fields(&mut oa);
        for body in sent.iter().chain([&oa]) {
            let text = body.to_string();
            assert!(!text.contains("cache_control") && !text.contains("system_blocks"), "{text}");
        }
        assert_eq!(sent[0]["system"], "intro\n\nrules");
    }

    #[test]
    fn cache_writes_are_counted_apart_from_fresh_input() {
        let mut t = SseToOpenAi::new("claude", "claude/x".into());
        let usage = json!({ "input_tokens": 1, "cache_read_input_tokens": 2, "cache_creation_input_tokens": 30,
            "cache_creation": { "ephemeral_5m_input_tokens": 10, "ephemeral_1h_input_tokens": 20 } });
        t.feed(&json!({ "type": "message_start", "message": { "usage": usage } })).unwrap();
        assert_eq!((t.usage.0, t.cached, t.cache_write), (33, 2, (10, 20)));
    }
}
