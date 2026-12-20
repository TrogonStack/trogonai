use super::*;

#[test]
fn a_turn_completed_frame_decodes() {
    let line = concat!(
        r#"{"schema_version":2,"seq":1,"timestamp_ms":10,"event":{"#,
        r#""turn_completed":{"files":[]}}}"#,
        "\n"
    );
    let frame = decode_conversation_frame(line).expect("a frame");
    assert_eq!(frame.event, ConversationEventKind::TurnCompleted);
}

#[test]
fn a_frame_without_a_newline_is_not_one() {
    assert_eq!(
        decode_conversation_frame(
            r#"{"schema_version":2,"seq":1,"timestamp_ms":10,"event":{"steering":{"text":"go"}}}"#
        ),
        Err(ConversationFrameError::InvalidFrame)
    );
}

/// `provider_replay` is emitted as an explicit JSON null whenever an
/// assistant turn has none, so a schema 1 frame carrying that null must
/// read the same as one that omits the key: both mean no replay. Before
/// this guard was switched to `optional_field`, a bare `.get(...).is_some()`
/// treated the null as present and rejected the frame.
#[test]
fn a_schema_one_assistant_frame_with_an_explicit_null_provider_replay_decodes() {
    let line = concat!(
        r#"{"schema_version":1,"seq":1,"timestamp_ms":10,"event":{"#,
        r#""assistant":{"text":"no replay here","provider_replay":null}}}"#,
        "\n"
    );
    let frame = decode_conversation_frame(line).expect("a frame with no replay");
    assert_eq!(frame.event, ConversationEventKind::Assistant);
}

/// Schema 1 predates `provider_replay`, so a frame that carries a real
/// replay object under schema 1 is still refused; only the explicit-null
/// case above was ever misread as present.
#[test]
fn a_schema_one_assistant_frame_with_a_real_provider_replay_is_refused() {
    let line = concat!(
        r#"{"schema_version":1,"seq":1,"timestamp_ms":10,"event":{"#,
        r#""assistant":{"text":"has a replay","provider_replay":"#,
        r#"{"source":{"model":"gpt-5"},"parts_json":"[]"}}}}"#,
        "\n"
    );
    assert_eq!(
        decode_conversation_frame(line),
        Err(ConversationFrameError::InvalidFrame)
    );
}

fn tool_call_line(issued_as: &str) -> String {
    format!(
        concat!(
            r#"{{"schema_version":2,"seq":1,"timestamp_ms":10,"event":{{"tool_call":{{"#,
            r#""call_id":"call_0#2","tool_name":"shell","arguments_json":"{{}}","issued_as":{}}}}}}}"#,
            "\n"
        ),
        issued_as
    )
}

#[test]
fn a_tool_call_frame_decodes_only_with_a_whole_issued_as() {
    // Frames written before `issued_as` existed do not have the key.
    let without = concat!(
        r#"{"schema_version":2,"seq":1,"timestamp_ms":10,"event":{"tool_call":{"#,
        r#""call_id":"call_0","tool_name":"shell","arguments_json":"{}"}}}"#,
        "\n"
    );
    let frame = decode_conversation_frame(without).expect("a frame without issued_as");
    assert_eq!(frame.event, ConversationEventKind::ToolCall);

    for issued_as in [
        r#"{"id":"call_0","source":{"provider":"gateway","model":"m"}}"#,
        r#"{"id":"call_0","source":{"provider":"codex","model":"gpt-5"}}"#,
        concat!(
            r#"{"id":"call_0","source":{"provider":{"name":"local","binding":""#,
            "0000000000000000000000000000000000000000000000000000000000000000",
            r#""},"model":"m"}}"#
        ),
    ] {
        let frame = decode_conversation_frame(&tool_call_line(issued_as)).expect(issued_as);
        assert_eq!(frame.event, ConversationEventKind::ToolCall, "{issued_as}");
    }

    let long_id = format!(
        r#"{{"id":"{}","source":{{"provider":"gateway","model":"m"}}}}"#,
        "x".repeat(MAX_CONVERSATION_IDENTITY_BYTES + 1)
    );
    for issued_as in [
        "null",
        r#""call_0""#,
        r#"["call_0"]"#,
        r#"{"source":{"provider":"gateway","model":"m"}}"#,
        r#"{"id":"","source":{"provider":"gateway","model":"m"}}"#,
        r#"{"id":7,"source":{"provider":"gateway","model":"m"}}"#,
        &long_id,
        r#"{"id":"call_0"}"#,
        r#"{"id":"call_0","source":null}"#,
        r#"{"id":"call_0","source":"gateway"}"#,
        r#"{"id":"call_0","source":{"model":"m"}}"#,
        r#"{"id":"call_0","source":{"provider":null,"model":"m"}}"#,
        r#"{"id":"call_0","source":{"provider":"","model":"m"}}"#,
        r#"{"id":"call_0","source":{"provider":7,"model":"m"}}"#,
        r#"{"id":"call_0","source":{"provider":"not a provider","model":"m"}}"#,
        // A configured provider is saved with its binding; its bare name is not a saved provider.
        r#"{"id":"call_0","source":{"provider":"local","model":"m"}}"#,
        r#"{"id":"call_0","source":{"provider":{"name":"local"},"model":"m"}}"#,
        r#"{"id":"call_0","source":{"provider":"gateway"}}"#,
        r#"{"id":"call_0","source":{"provider":"gateway","model":""}}"#,
        r#"{"id":"call_0","source":{"provider":"gateway","model":7}}"#,
    ] {
        assert_eq!(
            decode_conversation_frame(&tool_call_line(issued_as)),
            Err(ConversationFrameError::InvalidFrame),
            "issued_as {issued_as} should be refused"
        );
    }
}
