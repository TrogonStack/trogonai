use super::*;

#[test]
fn empty_error_display_is_specific() {
    let err = LiveKitEventType::new("").unwrap_err();
    assert_eq!(err.to_string(), "event_type must not be empty");
}

#[test]
fn invalid_character_error_display_is_specific() {
    let err = LiveKitEventType::new("room started").unwrap_err();
    assert_eq!(err.to_string(), "event_type contains invalid character: ' '");
}

#[test]
fn too_long_error_display_is_specific() {
    let long_event_type = "a".repeat(129);
    let err = LiveKitEventType::new(&long_event_type).unwrap_err();
    assert_eq!(err.to_string(), "event_type is too long: 129 bytes (max 128)");
}

#[test]
fn accepts_known_livekit_event_types() {
    for raw in ["room_started", "participant_connection_aborted", "agent_job_pending"] {
        let event_type = LiveKitEventType::new(raw).unwrap();
        assert_eq!(event_type.as_str(), raw);
    }
}

#[test]
fn accepts_dotted_event_types() {
    let event_type = LiveKitEventType::new("room.started").unwrap();
    assert_eq!(event_type.as_str(), "room.started");
}

#[test]
fn rejects_empty() {
    assert!(matches!(LiveKitEventType::new(""), Err(LiveKitEventTypeError::Empty)));
}

#[test]
fn rejects_wildcards() {
    assert!(LiveKitEventType::new("room_*").is_err());
    assert!(LiveKitEventType::new("room.>").is_err());
}

#[test]
fn rejects_whitespace() {
    assert!(LiveKitEventType::new("room started").is_err());
}

#[test]
fn rejects_malformed_dots() {
    assert!(LiveKitEventType::new(".room").is_err());
    assert!(LiveKitEventType::new("room.").is_err());
    assert!(LiveKitEventType::new("room..started").is_err());
}

#[test]
fn display_roundtrips() {
    let event_type = LiveKitEventType::new("participant_joined").unwrap();
    assert_eq!(event_type.to_string(), "participant_joined");
}

#[test]
fn deref_roundtrips_to_str() {
    let event_type = LiveKitEventType::new("participant_joined").unwrap();
    let event_type_str: &str = &event_type;
    assert_eq!(event_type_str, "participant_joined");
}
