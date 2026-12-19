use super::*;

const DONE: &str = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"usage\":{\"input_tokens\":11,\"output_tokens\":7}}}\n\n";
const DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"🌍\"}\n\n";

fn observe(status: u16, media: Option<&str>, body: &[u8], step: usize) -> Outcome {
    let mut observer = Observer::new(status, media);
    for chunk in body.chunks(step) {
        observer.push(chunk);
    }
    observer.finish()
}

fn stream(events: &str) -> Outcome {
    observe(200, Some("text/event-stream"), events.as_bytes(), 3)
}

#[test]
fn fragmented_events_consume_each_token_count_once() {
    let body = format!(
        "\u{feff}: keepalive\n\nevent: response.created\ndata: {{\"response\":{{\"id\":\"r\"}}}}\n\n\
        {DELTA}{}data: [DONE]\n\n",
        DONE.replace(",\"usage\"", ",\ndata: \"usage\""),
    );
    let expected = Outcome {
        output: Some("text"),
        input_tokens: Some(11),
        output_tokens: Some(7),
        ..Outcome::empty("completed")
    };
    for ending in ["\n", "\r\n", "\r"] {
        let body = body.replace('\n', ending);
        for media in [
            Some("text/event-stream; charset=UTF-8"),
            Some("text/plain"),
            Some("application/octet-stream"),
            None,
        ] {
            for size in [1, 2, 7, body.len()] {
                let mut outcome = observe(200, media, body.as_bytes(), size);
                assert!(outcome.first_chunk.take().is_some());
                assert_eq!(outcome, expected);
            }
        }
    }
}

#[test]
fn first_chunk_is_the_first_decoded_output_event() {
    let mut observer = Observer::new(200, Some("text/event-stream"));
    observer.push(b": keepalive\n\n");
    for event in [
        r#"{"type":"response.created","response":{"id":"r","model":"gpt-6"}}"#,
        r#"{"type":"response.in_progress","response":{"usage":{"input_tokens":1}}}"#,
        r#"{"type":"response.output_item.added","item":{"type":"message","role":"assistant","content":[]}}"#,
        r#"{"type":"response.output_item.added","item":{"type":"function_call","call_id":"id","arguments":""}}"#,
        r#"{"type":"response.output_item.added","item":{"type":"reasoning","signature":"signature"}}"#,
        r#"{"type":"response.output_text.delta","delta":""}"#,
        r#"{"type":"response.reasoning_summary_text.delta","delta":null}"#,
        r#"{"type":"response.unknown","delta":"private"}"#,
    ] {
        observer.push(format!("data: {event}\n\n").as_bytes());
        assert!(observer.first_chunk().is_none());
    }
    for byte in DELTA.as_bytes().split_last().unwrap().1 {
        observer.push(&[*byte]);
        assert!(observer.first_chunk().is_none());
    }
    let before = Instant::now();
    observer.push(b"\n");
    let first = observer.first_chunk().unwrap();
    assert!((before..=Instant::now()).contains(&first));
    observer.push(DELTA.as_bytes());
    observer.push(DONE.as_bytes());
    assert_eq!(observer.first_chunk(), Some(first));
    let outcome = observer.finish();
    assert_eq!(outcome.first_chunk, Some(first));
    assert_eq!(outcome.result, "completed");
}

#[test]
fn reasoning_tools_refusals_and_media_are_stream_output_even_without_text() {
    for event in [
        r#"{"type":"response.reasoning_text.delta","delta":"private"}"#,
        r#"{"type":"response.reasoning_summary_text.delta","delta":"private"}"#,
        r#"{"type":"response.output_item.done","item":{"type":"reasoning","encrypted_content":"private"}}"#,
        r#"{"type":"response.output_item.added","item":{"type":"function_call","name":"private"}}"#,
        r#"{"type":"response.function_call_arguments.delta","delta":"private"}"#,
        r#"{"type":"response.custom_tool_call_input.delta","delta":"private"}"#,
        r#"{"type":"response.refusal.delta","delta":"private"}"#,
        r#"{"type":"response.audio.delta","delta":"private"}"#,
        r#"{"type":"response.image_generation_call.partial_image","partial_image_b64":"private"}"#,
        r#"{"type":"response.content_part.done","part":{"type":"refusal","refusal":"private"}}"#,
        r#"{"type":"response.completed","response":{"output":[{"type":"function_call","arguments":"private"}]}}"#,
    ] {
        let outcome = stream(&format!("data: {event}\n\n{DONE}"));
        assert_eq!(outcome.result, "completed");
        assert!(outcome.first_chunk.is_some());
        assert!(!format!("{outcome:?}").contains("private"));
    }
    assert!(stream(DONE).first_chunk.is_none());
    assert!(
        stream("data: {\"type\":\"response.output_text.delta\",\"delta\":1}\n\n")
            .first_chunk
            .is_none()
    );
}

#[test]
fn first_output_survives_truncation_and_terminal_errors() {
    for end in ["", "data: {\n\n", "data: {\"type\":\"error\"}\n\n"] {
        let mut observer = Observer::new(200, None);
        observer.push(DELTA.as_bytes());
        let first = observer.first_chunk().unwrap();
        observer.push(end.as_bytes());
        if !end.is_empty() {
            assert_eq!(observer.terminal_failure().unwrap().first_chunk, Some(first));
        }
        let result = observer.finish();
        assert_ne!(result.result, "completed");
        assert_eq!(result.first_chunk, Some(first));
        assert_eq!(result.output_tokens, None);
    }
}

#[test]
fn terminal_metadata_is_bounded_and_never_changes_token_totals() {
    for status in ["completed", "incomplete", "cancelled", "failed"] {
        let document = format!(
            r#"{{"object":"response","status":"{status}","id":"r","model":"gpt-6","output":[],
            "usage":{{"input_tokens":11,"input_tokens_details":{{"cached_tokens":9}},
                       "output_tokens":7,"output_tokens_details":{{"reasoning_tokens":2}}}}}}"#
        )
        .replace('\n', "");
        let json = observe(200, Some("application/json"), document.as_bytes(), 1);
        let sse = stream(&format!(
            "data: {{\"type\":\"response.{status}\",\"response\":{document}}}\n\n"
        ));
        assert_eq!(json, sse);
        assert_eq!(json.first_chunk, None);
        assert_eq!(json.response_model, Some("gpt-6"));
        assert_eq!((json.input_tokens, json.output_tokens), (Some(11), Some(7)));
        assert_eq!((json.cache_read_tokens, json.reasoning_tokens), (Some(9), Some(2)));
    }
}

#[test]
fn invalid_details_and_private_model_names_are_not_exported() {
    for bad in ["-1", "1.5", "null", "3", "9223372036854775808", r#""private""#] {
        let doc = format!(
            r#"{{"status":"completed","output":[],"model":"gpt-6-private",
          "usage":{{"input_tokens":2,"input_tokens_details":{{"cached_tokens":{bad}}},
          "output_tokens":2,"output_tokens_details":{{"reasoning_tokens":{bad}}}}}}}"#
        );
        let outcome = observe(200, None, doc.as_bytes(), 1);
        assert_eq!(outcome.result, "completed");
        assert_eq!(outcome.response_model, None);
        assert_eq!((outcome.cache_read_tokens, outcome.reasoning_tokens), (None, None));
        assert!(!format!("{outcome:?}").contains("private"));
    }
    let wrong_response = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"other\"}}\n\n";
    let failed = r#"{"type":"response.failed","response":{"id":"r","status":"failed","model":"gpt-6","usage":{"input_tokens":9}}}"#;
    let outcome = stream(&format!("{wrong_response}data: {failed}\n\n"));
    assert_eq!(outcome.result, "provider_error");
    assert_eq!((outcome.response_model, outcome.input_tokens), (None, None));
}

#[test]
fn a_partial_answer_never_conceals_a_provider_error() {
    for (frame, expected) in [
        (
            r#"{"type":"response.failed","response":{"error":{"code":"insufficient_quota"}}}"#,
            "quota",
        ),
        (r#"{"error":{"type":"credit_balance_exhausted"}}"#, "quota"),
        (r#"{"type":"error","code":"usage_limit_reached"}"#, "usage_limit"),
        (
            r#"{"type":"error","error":{"type":"rate_limit_exceeded"}}"#,
            "rate_limited",
        ),
        (
            r#"{"type":"response.failed","error":{"message":"insufficient_quota"}}"#,
            "provider_error",
        ),
        (
            r#"{"type":"response.incomplete","response":{"status":"incomplete"}}"#,
            "incomplete",
        ),
        (r#"{"type":"response.cancelled"}"#, "incomplete"),
    ] {
        let result = stream(&format!("{DELTA}data: {frame}\n\n{DONE}"));
        assert_eq!(result.result, expected);
        assert_eq!(result.output, None);
        assert_eq!(result.output_tokens, None);
    }
}

#[test]
fn only_structured_provider_codes_change_http_failures() {
    for (status, body, expected) in [
        (429, "slow down", "rate_limited"),
        (429, r#"{"error":{"code":"insufficient_quota"}}"#, "quota"),
        (429, r#"{"error":{"message":"insufficient_quota"}}"#, "rate_limited"),
        (402, "payment", "payment_required"),
        (401, r#"{"code":"insufficient_quota"}"#, "unauthorized"),
        (503, r#"{"code":"insufficient_quota"}"#, "provider_error"),
        (403, r#"{"status":"completed","output":[]}"#, "provider_error"),
        (200, r#"{"error":{"code":"usage_limit_reached"}}"#, "usage_limit"),
        (200, r#"{"code":"insufficient_quota"}"#, "quota"),
        (
            200,
            r#"{"status":"failed","error":{"message":"private"}}"#,
            "provider_error",
        ),
    ] {
        let result = observe(status, Some("application/problem+json"), body.as_bytes(), 1);
        assert_eq!(result.result, expected);
        assert_eq!(result.output, None);
    }
}

#[test]
fn only_an_unambiguous_terminal_frame_completes_a_stream() {
    for invalid in [
        "",
        DELTA,
        "data: [DONE]\n\n",
        DONE.trim_end(),
        "data: {\n\n",
        "event: error\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"incomplete\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"output\":\"private\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"bad model\",\"output\":[]}}\n\n",
    ] {
        assert_eq!(stream(invalid).result, "incomplete");
    }
    let start = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"different\"}}\n\n";
    assert_eq!(stream(&format!("{start}{DONE}")).result, "incomplete");
    assert_eq!(stream(&format!("data: [DONE]\n\n{DONE}")).result, "incomplete");
    assert_eq!(stream(&format!("data: {{\n\n{DONE}")).result, "incomplete");
    assert_eq!(
        stream(&format!("data: {{\"type\":\"response.unknown\"}}\n\n{DONE}")).result,
        "completed"
    );
    assert_eq!(observe(200, None, b"data: \xff\n\n", 1).result, "incomplete");
    assert_eq!(
        observe(200, None, format!("private\n\n{DONE}").as_bytes(), 1).result,
        "incomplete"
    );
    assert_eq!(observe(200, Some("text/html"), DONE.as_bytes(), 1).result, "incomplete");
}

#[test]
fn documents_and_terminal_items_override_provisional_text() {
    for (output, expected) in [
        (r#"[{"type":"function_call","arguments":"private"}]"#, "non_text"),
        (r#"[{"type":"reasoning","summary":"private"}]"#, "non_text"),
        (
            r#"[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"private"}]}]"#,
            "text",
        ),
        (
            r#"[{"type":"message","role":"assistant","content":[{"type":"output_text","text":" "}]}]"#,
            "empty",
        ),
    ] {
        let doc =
            format!(r#"{{"status":"completed","output":{output},"usage":{{"input_tokens":0,"output_tokens":3}}}}"#);
        for media in [Some("application/json"), Some("application/vnd.example+json"), None] {
            let outcome = observe(200, media, format!(" \n{doc}").as_bytes(), 1);
            assert_eq!(outcome.output, Some(expected));
            assert_eq!((outcome.input_tokens, outcome.output_tokens), (Some(0), Some(3)));
            assert!(!format!("{outcome:?}").contains("private"));
        }
        let sse = format!("{DELTA}event: response.completed\ndata: {{\"response\":{doc}}}\n\n");
        assert_eq!(stream(&sse).output, Some(expected));
    }
    assert_eq!(stream(DONE).output, Some("empty"));
    let item = "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\"}}\n\n";
    assert_eq!(stream(&format!("{DELTA}{item}{DONE}")).output, Some("non_text"));
    let text = "data: {\"type\":\"response.output_text.done\",\"text\":\"\"}\n\n";
    assert_eq!(stream(&format!("{DELTA}{text}{DONE}")).output, Some("empty"));
    let part =
        "data: {\"type\":\"response.content_part.done\",\"part\":{\"type\":\"output_text\",\"text\":\"private\"}}\n\n";
    let meta = "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\"}}\n\n";
    assert_eq!(stream(&format!("{part}{meta}{DONE}")).output, Some("text"));
}

#[test]
fn invalid_output_cannot_claim_success_or_billable_usage() {
    for item in [
        r#"{"type":"error"}"#,
        r#"{"type":"message","role":"user","content":[]}"#,
        r#"{"type":"message","role":"assistant","content":[{"type":"output_text"}]}"#,
        r#"{"type":"function_call","status":"failed"}"#,
        r#"{"type":"message","role":"assistant","status":"incomplete"}"#,
    ] {
        let doc = format!(r#"{{"status":"completed","output":[{item}],"usage":{{"input_tokens":99}}}}"#);
        let result = observe(200, None, doc.as_bytes(), 2);
        assert_eq!(result.result, "incomplete");
        assert_eq!(result.input_tokens, None);
    }
    for raw in ["-1", "1.25", "18446744073709551616", "null", r#""redacted""#] {
        let doc = format!(r#"{{"status":"completed","output":[],"usage":{{"input_tokens":{raw}}}}}"#);
        let result = observe(200, None, doc.as_bytes(), 1);
        assert_eq!(result.output, Some("empty"));
        assert_eq!((result.input_tokens, result.output_tokens), (None, None));
    }
}

#[test]
fn oversized_bodies_stop_observation_without_more_buffering() {
    let bytes = vec![b'x'; constants::MAX_BYTES + 1];
    let mut observer = Observer::new(200, None);
    observer.push(&bytes);
    observer.push(DONE.as_bytes());
    assert_eq!(observer.finish().result, "incomplete");
    let body = format!(
        r#"{{"code":"insufficient_quota","message":"{}"}}"#,
        "x".repeat(16 * 1024)
    );
    assert_eq!(observe(429, None, body.as_bytes(), 128).result, "rate_limited");
}

#[test]
fn partial_usage_requires_a_matching_terminal_response() {
    let start = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r\"}}\n\n";
    let partial = "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r\",\"usage\":{\"input_tokens\":8,\"output_tokens\":3}}}\n\n";
    let outcome = stream(&format!("{start}{DELTA}{partial}"));
    assert_eq!(outcome.result, "incomplete");
    assert_eq!(outcome.output, None);
    assert_eq!((outcome.input_tokens, outcome.output_tokens), (Some(8), Some(3)));
    let mismatch = stream(&format!("{}{partial}", start.replace("\"r\"", "\"other\"")));
    assert_eq!((mismatch.input_tokens, mismatch.output_tokens), (None, None));
}

#[test]
fn part_budget_caps_sparse_indices_and_a_split_oversize_event_stays_incomplete() {
    let mut observer = Observer::new(200, None);
    for i in 0..=constants::MAX_PARTS {
        let frame =
            format!("data: {{\"type\":\"response.output_text.delta\",\"delta\":\"x\",\"output_index\":{i}}}\n\n");
        observer.push(frame.as_bytes());
    }
    observer.push(DONE.as_bytes());
    assert_eq!(observer.finish().result, "incomplete");

    let mut observer = Observer::new(200, Some("text/event-stream"));
    observer.push(b": ");
    for _ in 0..constants::MAX_BYTES / 4096 {
        observer.push(&[b'x'; 4096]);
    }
    observer.push(b"\n\n");
    observer.push(DONE.as_bytes());
    assert_eq!(observer.finish().result, "incomplete");
}

#[test]
fn chunk_timings_follow_decoded_output_instead_of_transport_frames() {
    let body = format!(
        ": ping\n\n{DELTA}data: {{\"type\":\"response.output_text.delta\",\"delta\":\"\"}}\n\n\
        : ping\n\n{DELTA}data: {{\"type\":\"response.output_text.done\",\"text\":\"summary\"}}\n\n\
        data: {{\"type\":\"response.completed\",\"response\":{{\"status\":\"completed\",\"output\":[{{\"type\":\"function_call\",\"name\":\"tool\"}}]}}}}\n\n"
    );
    for step in [1, 11, body.len()] {
        let mut observer = Observer::new(200, None);
        let mut chunks = Vec::new();
        for bytes in body.as_bytes().chunks(step) {
            observer.push_with(bytes, |now, prev| chunks.push((now, prev)));
        }
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].1, None);
        assert_eq!(chunks[1].1, Some(chunks[0].0));
        assert_eq!(observer.finish().first_chunk, Some(chunks[0].0));
    }
}
