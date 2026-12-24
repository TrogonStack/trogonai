use super::*;

const TWO_CALLS: &str = concat!(
    r#"{"choices":[{"finish_reason":"tool_calls","message":{"content":"hello","tool_calls":["#,
    r#"{"id":"r-call","function":{"name":"write_file","arguments":"{}"}},"#,
    r#"{"id":"t-call","function":{"name":"read_file","arguments":"{\"path\":\"src/main.rs\"}"}}"#,
    r#"]}}]}"#,
);

#[test]
fn a_completion_outlives_the_body_it_was_read_from() {
    let body = String::from(TWO_CALLS);
    let completion = parse_completion(&body).expect("well-formed");
    drop(body);

    assert_eq!(completion.content.as_deref(), Some("hello"));
    assert_eq!(completion.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(completion.tool_calls.len(), 2);
    assert_eq!(completion.tool_calls[0].id.as_str(), "r-call");
    assert_eq!(completion.tool_calls[0].name.as_str(), "write_file");
    assert_eq!(completion.tool_calls[0].arguments_json, "{}");
    assert_eq!(completion.tool_calls[1].arguments_json, r#"{"path":"src/main.rs"}"#);
}

#[test]
fn an_entry_that_is_not_a_call_is_skipped_and_the_rest_are_kept() {
    let body = concat!(
        r#"{"choices":[{"message":{"content":"ok","tool_calls":["#,
        "42,",
        r#"{"id":7,"function":{"name":"bad","arguments":"{}"}},"#,
        r#"{"id":"call_0","function":{"name":"no_arguments"}},"#,
        r#"{"id":"r-call","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}"#,
        r#"]}}]}"#,
    );

    let completion = parse_completion(body).expect("the valid entry survives");

    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].id.as_str(), "r-call");
    assert_eq!(completion.tool_calls[0].name.as_str(), "read_file");
    assert_eq!(completion.tool_calls[0].arguments_json, r#"{"path":"a"}"#);
}

#[test]
fn arguments_that_are_not_one_document_reject_the_whole_response() {
    let body = concat!(
        r#"{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":["#,
        r#"{"id":"r-call","function":{"name":"read_file","arguments":"{]"}}"#,
        r#"]}}]}"#,
    );

    assert_eq!(
        parse_completion(body),
        Err(MalformedCompletionError::MalformedToolArguments)
    );
}

#[test]
fn arguments_that_repeat_a_key_reject_the_whole_response() {
    let body = concat!(
        r#"{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":["#,
        r#"{"id":"r-call","function":{"name":"read_file","arguments":"{\"depth\":1,\"depth\":2}"}}"#,
        r#"]}}]}"#,
    );

    assert_eq!(
        parse_completion(body),
        Err(MalformedCompletionError::MalformedToolArguments)
    );
}

#[test]
fn a_call_the_encoder_would_refuse_to_send_is_refused_where_it_is_read() {
    let nameless = concat!(
        r#"{"choices":[{"message":{"tool_calls":["#,
        r#"{"id":"r-call","function":{"name":"","arguments":"{}"}}"#,
        r#"]}}]}"#,
    );
    assert_eq!(parse_completion(nameless), Err(MalformedCompletionError::EmptyToolName));

    let unidentified = concat!(
        r#"{"choices":[{"message":{"tool_calls":["#,
        r#"{"id":"","function":{"name":"read_file","arguments":"{}"}}"#,
        r#"]}}]}"#,
    );
    assert_eq!(
        parse_completion(unidentified),
        Err(MalformedCompletionError::EmptyToolCallId)
    );
}

#[test]
fn a_body_that_repeats_a_key_is_refused_rather_than_resolved() {
    let body = r#"{"choices":[{"message":{"content":"first"}}],"choices":[{"message":{"content":"second"}}]}"#;

    assert_eq!(parse_completion(body), Err(MalformedCompletionError::RepeatedKey));
}

#[test]
fn a_response_missing_its_frame_names_the_part_that_was_missing() {
    for (body, expected) in [
        ("not json at all", MalformedCompletionError::NotJson("syntax")),
        (r#"{"choices":"#, MalformedCompletionError::NotJson("eof")),
        ("[]", MalformedCompletionError::NotAnObject),
        ("{}", MalformedCompletionError::NoChoices),
        (r#"{"choices":{}}"#, MalformedCompletionError::NoChoices),
        (r#"{"choices":[]}"#, MalformedCompletionError::NoChoices),
        (r#"{"choices":[7]}"#, MalformedCompletionError::ChoiceNotAnObject),
        (r#"{"choices":[{}]}"#, MalformedCompletionError::NoMessage),
        (
            r#"{"choices":[{"message":"hello"}]}"#,
            MalformedCompletionError::NoMessage,
        ),
    ] {
        assert_eq!(parse_completion(body), Err(expected), "{body}");
    }
}

#[test]
fn only_a_reason_the_gateway_defines_is_read_and_an_undefined_one_is_fatal() {
    for (raw, expected) in [
        ("stop", Some(FinishReason::Stop)),
        ("tool_calls", Some(FinishReason::ToolCalls)),
        ("tool-calls", Some(FinishReason::ToolCalls)),
        ("content_filter", Some(FinishReason::ContentFilter)),
        ("content-filter", Some(FinishReason::ContentFilter)),
        ("", None),
    ] {
        let body = format!(r#"{{"choices":[{{"finish_reason":"{raw}","message":{{}}}}]}}"#);
        let completion = parse_completion(&body).expect("a defined reason parses");
        assert_eq!(completion.finish_reason, expected, "{raw}");
    }

    for body in [
        r#"{"choices":[{"finish_reason":"toolCalls","message":{}}]}"#,
        r#"{"choices":[{"finish_reason":"STOP","message":{}}]}"#,
    ] {
        assert_eq!(
            parse_completion(body),
            Err(MalformedCompletionError::UnknownFinishReason),
            "{body}"
        );
    }
}

#[test]
fn a_reason_the_provider_did_not_send_is_an_interruption_and_not_a_stop() {
    let completion = parse_completion(r#"{"choices":[{"message":{"content":"half"}}]}"#).expect("no reason");

    assert_eq!(completion.finish_reason, None);
    assert_eq!(
        completion.disposition(),
        trogonai_harness_types::completion::Disposition::Interrupted
    );
}

#[test]
fn content_that_is_not_a_string_is_no_content_at_all() {
    for body in [
        r#"{"choices":[{"message":{}}]}"#,
        r#"{"choices":[{"message":{"content":null}}]}"#,
        r#"{"choices":[{"message":{"content":["hello"]}}]}"#,
    ] {
        let completion = parse_completion(body).expect("a frame with no text");
        assert_eq!(completion.content, None, "{body}");
        assert!(completion.tool_calls.is_empty());
    }
}

#[test]
fn a_second_choice_is_never_read() {
    let body = concat!(
        r#"{"choices":[{"message":{"content":"first"}},"#,
        r#"{"message":{"content":"second","tool_calls":[{"id":"r-call","function":{"name":"rm","arguments":"{}"}}]}}]}"#,
    );

    let completion = parse_completion(body).expect("the first choice is the answer");

    assert_eq!(completion.content.as_deref(), Some("first"));
    assert!(completion.tool_calls.is_empty());
}
