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
