use super::*;

#[test]
fn a_message_id_is_held_to_the_rules_of_a_join_key() {
    assert!(MessageId::new("0123456789abcdef0123456789abcdef").is_ok());
    assert!(MessageId::new("m".repeat(MAX_WORK_ID_BYTES)).is_ok());
    assert!(MessageId::new("m".repeat(MAX_WORK_ID_BYTES + 1)).is_err());
    assert!(MessageId::new("").is_err());
    assert!(MessageId::new("a\0b").is_err());
}

#[test]
fn rejects_empty() {
    assert_eq!(SessionId::new(""), Err(IdError::Empty { kind: "session" }));
}

#[test]
fn a_session_that_could_name_somewhere_else_is_not_a_session() {
    for raw in [
        ".",
        "..",
        "../outside",
        "/tmp/outside",
        "nested/session",
        "nested\\session",
        "sess\0ion",
        "sessi\u{00ff}n",
    ] {
        assert!(
            matches!(SessionId::new(raw), Err(IdError::NotAName { .. })),
            "{raw:?} names somewhere else"
        );
    }
}

#[test]
fn a_session_named_longer_than_a_filename_may_be_is_refused() {
    assert!(SessionId::new("a".repeat(MAX_SESSION_ID_BYTES)).is_ok());
    assert!(matches!(
        SessionId::new("a".repeat(MAX_SESSION_ID_BYTES + 1)),
        Err(IdError::TooLong { .. })
    ));
}

#[test]
fn a_dot_inside_a_session_name_is_not_a_dot_directory() {
    for raw in [".hidden-session", "session..branch", "session.v3", "last"] {
        assert_eq!(SessionId::new(raw).expect("a name a directory may have").as_str(), raw);
    }
}

#[test]
fn the_other_identifiers_ask_only_that_they_hold_something() {
    assert!(ToolCallId::new("call/42:x").is_ok());
}

#[test]
fn a_join_key_too_long_to_store_beside_a_turn_is_refused() {
    assert!(WorkId::new("w".repeat(MAX_WORK_ID_BYTES)).is_ok());
    assert!(matches!(
        WorkId::new("w".repeat(MAX_WORK_ID_BYTES + 1)),
        Err(IdError::TooLong { .. })
    ));
}

#[test]
fn a_join_key_that_would_be_cut_short_somewhere_is_refused() {
    assert!(matches!(WorkId::new("work\0hidden"), Err(IdError::NotAName { .. })));
    assert!(WorkId::new("work-\u{03bb}").is_ok(), "any other text is a key");
}

#[test]
fn a_stored_identifier_is_held_to_the_same_rule_as_a_built_one() {
    assert!(serde_json::from_str::<SessionId>(r#""../outside""#).is_err());
    assert!(serde_json::from_str::<WorkId>(r#""""#).is_err());
    assert_eq!(
        serde_json::from_str::<WorkId>(r#""job-9""#).expect("a stored key"),
        WorkId::new("job-9").expect("a key")
    );
}

#[test]
fn round_trips_text() {
    let id = ToolCallId::new("call_42").expect("non-empty");
    assert_eq!(id.as_str(), "call_42");
    assert_eq!(id.to_string(), "call_42");
}

#[test]
fn a_name_written_into_the_source_is_the_same_name_read_at_run_time() {
    use std::collections::HashSet;

    const BASH: ToolName = ToolName::from_static("bash");
    let read = ToolName::new("bash".to_owned()).expect("a tool name");
    assert_eq!(BASH, read);
    assert_eq!(serde_json::to_string(&BASH).expect("serializes"), "\"bash\"");
    assert!(HashSet::from([read]).contains(&BASH));
    assert_eq!(BASH.into_string(), "bash");
}
