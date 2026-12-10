use super::*;

/// Encodes one event stream frame with string headers, for tests.
fn frame(message_type: &str, event_type: &str, payload: &Value) -> Vec<u8> {
    let mut headers = Vec::new();
    for (k, v) in [(":message-type", message_type), (":event-type", event_type), (":content-type", "application/json")] {
        headers.push(k.len() as u8);
        headers.extend_from_slice(k.as_bytes());
        headers.push(7);
        headers.extend_from_slice(&(v.len() as u16).to_be_bytes());
        headers.extend_from_slice(v.as_bytes());
    }
    let body = payload.to_string().into_bytes();
    let total = (12 + headers.len() + body.len() + 4) as u32;
    let mut f = Vec::new();
    f.extend_from_slice(&total.to_be_bytes());
    f.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    let prelude_crc = crc32(&f);
    f.extend_from_slice(&prelude_crc.to_be_bytes());
    f.extend_from_slice(&headers);
    f.extend_from_slice(&body);
    let crc = crc32(&f);
    f.extend_from_slice(&crc.to_be_bytes());
    f
}

fn event(event_type: &str, payload: Value) -> Vec<u8> {
    frame("event", event_type, &payload)
}

fn run(bytes: &[u8]) -> (SseToOpenAi, String) {
    let mut tr = SseToOpenAi::new("kiro", "kr/x".into());
    let mut s = KiroStream::default();
    let mut out = s.push(&mut tr, bytes).unwrap().concat();
    out += &s.finish(&mut tr).concat();
    (tr, out)
}

mod crc32 {
    use super::super::crc32;

    #[test]
    fn matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}

mod event_stream_decoder {
    use super::*;

    #[test]
    fn decodes_a_complete_frame() {
        let frames = EventStreamDecoder::default().push(&event("assistantResponseEvent", json!({"content":"hi"}))).unwrap();
        assert_eq!(
            frames,
            vec![Frame { message_type: "event".into(), event_type: "assistantResponseEvent".into(), payload: json!({"content":"hi"}) }]
        );
    }

    #[test]
    fn waits_for_a_frame_split_across_chunks() {
        let bytes = event("assistantResponseEvent", json!({"content":"hi"}));
        let mut d = EventStreamDecoder::default();
        let first = d.push(&bytes[..10]).unwrap();
        let second = d.push(&bytes[10..]).unwrap();
        assert_eq!((first.len(), second.len()), (0, 1));
    }

    #[test]
    fn decodes_several_frames_in_one_chunk() {
        let mut bytes = event("assistantResponseEvent", json!({"content":"a"}));
        bytes.extend(event("assistantResponseEvent", json!({"content":"b"})));
        assert_eq!(EventStreamDecoder::default().push(&bytes).unwrap().len(), 2);
    }

    #[test]
    fn rejects_a_corrupted_prelude() {
        let mut bytes = event("assistantResponseEvent", json!({"content":"hi"}));
        bytes[9] ^= 0xFF;
        assert!(EventStreamDecoder::default().push(&bytes).is_err());
    }

    #[test]
    fn rejects_a_corrupted_payload() {
        let mut bytes = event("assistantResponseEvent", json!({"content":"hi"}));
        let n = bytes.len();
        bytes[n - 6] ^= 0xFF;
        assert!(EventStreamDecoder::default().push(&bytes).is_err());
    }
}

mod kiro_stream {
    use super::*;

    #[test]
    fn text_becomes_content() {
        assert!(run(&event("assistantResponseEvent", json!({"content":"hello"}))).1.contains("\"content\":\"hello\""));
    }

    #[test]
    fn thinking_blocks_are_hidden_from_content() {
        let (_, out) = run(&event("assistantResponseEvent", json!({"content":"<thinking>plan</thinking>answer"})));
        assert!(out.contains("\"content\":\"answer\"") && !out.contains("plan"), "{out}");
    }

    #[test]
    fn thinking_spanning_events_is_hidden() {
        let mut b = event("assistantResponseEvent", json!({"content":"<thinking>a"}));
        b.extend(event("assistantResponseEvent", json!({"content":"b</thinking>c"})));
        let (_, out) = run(&b);
        assert!(out.contains("\"content\":\"c\"") && !out.contains("\"content\":\"a"), "{out}");
    }

    #[test]
    fn reasoning_events_become_reasoning_content() {
        assert!(run(&event("reasoningContentEvent", json!({"text":"hmm"}))).1.contains("\"reasoning_content\":\"hmm\""));
    }

    #[test]
    fn fragmented_tool_input_is_joined_into_one_call() {
        let mut b = event("toolUseEvent", json!({"toolUseId":"t1","name":"ls","input":"{\"p\":"}));
        b.extend(event("toolUseEvent", json!({"toolUseId":"t1","name":"ls","input":"1}"})));
        assert!(run(&b).1.contains(r#""arguments":"{\"p\":1}""#));
    }

    #[test]
    fn a_tool_call_finishes_with_tool_calls() {
        let (_, out) = run(&event("toolUseEvent", json!({"toolUseId":"t1","name":"ls","input":"{}"})));
        assert!(out.contains("\"finish_reason\":\"tool_calls\""), "{out}");
    }

    #[test]
    fn max_tokens_finishes_with_length() {
        assert!(run(&event("messageStopEvent", json!({"stopReason":"max_tokens"}))).1.contains("\"finish_reason\":\"length\""));
    }

    #[test]
    fn metrics_set_usage() {
        assert_eq!(run(&event("metricsEvent", json!({"inputTokens":12,"outputTokens":3}))).0.usage, (12, 3));
    }

    #[test]
    fn ends_with_done() {
        assert!(run(&event("assistantResponseEvent", json!({"content":"x"}))).1.ends_with("data: [DONE]\n\n"));
    }

    #[test]
    fn exception_frames_become_errors() {
        let mut tr = SseToOpenAi::new("kiro", "kr/x".into());
        let err =
            KiroStream::default().push(&mut tr, &frame("exception", "ThrottlingException", &json!({"message":"slow down"}))).unwrap_err();
        assert!(err.contains("slow down"), "{err}");
    }
}

mod openai_to_kiro {
    use super::*;

    fn sample() -> Value {
        openai_to_kiro(
            &json!({"messages":[
                    {"role":"system","content":"Be brief"},
                    {"role":"user","content":"hi"},
                    {"role":"assistant","content":"","tool_calls":[{"id":"c1","function":{"name":"read file","arguments":"{\"p\":1}"}}]},
                    {"role":"tool","tool_call_id":"c1","content":"ok"}
                ],"tools":[{"function":{"name":"read file","parameters":{"type":"object","additionalProperties":false,"required":[]}}}]}),
            "claude-sonnet-4.5",
            "conv-1",
            Some("arn:x"),
        )
    }

    #[test]
    fn wraps_system_text_in_instructions_on_the_first_user_turn() {
        let first = sample()["conversationState"]["history"][0]["userInputMessage"]["content"].as_str().unwrap().to_string();
        assert!(first.starts_with("<instructions>\nBe brief\n</instructions>") && first.ends_with("hi"), "{first}");
    }

    #[test]
    fn assistant_tool_calls_become_tool_uses_with_parsed_input() {
        assert_eq!(sample()["conversationState"]["history"][1]["assistantResponseMessage"]["toolUses"][0]["input"]["p"], 1);
    }

    #[test]
    fn tool_results_are_sent_on_the_current_message() {
        let cur = &sample()["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(cur["userInputMessageContext"]["toolResults"][0]["toolUseId"], "c1");
    }

    #[test]
    fn tool_names_are_sanitised() {
        let cur = &sample()["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(cur["userInputMessageContext"]["tools"][0]["toolSpecification"]["name"], "read_file");
    }

    #[test]
    fn schemas_drop_fields_kiro_rejects() {
        let cur = &sample()["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(cur["userInputMessageContext"]["tools"][0]["toolSpecification"]["inputSchema"]["json"], json!({"type":"object"}));
    }

    #[test]
    fn carries_the_profile_arn() {
        assert_eq!(sample()["profileArn"], "arn:x");
    }

    #[test]
    fn consecutive_user_messages_are_merged() {
        let b = openai_to_kiro(&json!({"messages":[{"role":"user","content":"a"},{"role":"user","content":"b"}]}), "m", "c", None);
        assert!(b["conversationState"]["history"].as_array().is_some_and(Vec::is_empty));
    }
}
