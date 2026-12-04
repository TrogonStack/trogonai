use serde_json::Value;

use super::{decode_json, envelope_evidence, is_component_publication_event, is_read_projection_frame};
use crate::logical_read::{IMAGE_FRAME_SCHEMA, TEXT_FRAME_SCHEMA, is_projection_schema};

/// Frames that probe the top-level shape: projection schemas, escaped and
/// duplicated keys, nested impostors, non-integer schemas and broken JSON.
fn frames() -> Vec<String> {
    let mut frames = vec![
        r#"{"schema_version":3,"seq":1,"timestamp_ms":1,"event":{"user":{"text":"hi"}}}"#.to_owned(),
        r#"{"schema_version":3,"seq":1,"read_projection":{}}"#.to_owned(),
        r#"{"schema_version":3,"seq":1,"read_projection":{}}"#.to_owned(),
        r#"{"schema_version":6,"seq":1}"#.to_owned(),
        r#"{"schema_version":3,"schema_version":6,"seq":1}"#.to_owned(),
        r#"{"seq":1,"event":{"read_projection":{},"schema_version":6}}"#.to_owned(),
        r#"{"schema_version":6.0,"seq":1}"#.to_owned(),
        r#"{"schema_version":-6,"seq":1}"#.to_owned(),
        r#"{"schema_version":"6","seq":1}"#.to_owned(),
        r#"{"schema_version":18446744073709551616,"seq":1}"#.to_owned(),
        r#"{"schema_version":6,"seq":1"#.to_owned(),
        r#"[{"schema_version":6}]"#.to_owned(),
        r#"{"read_projection":null,"read_projection":null}"#.to_owned(),
        String::new(),
    ];
    for schema in 0..=12_u8 {
        frames.push(format!(r#"{{"schema_version":{schema},"seq":1}}"#));
    }
    frames
}

/// The check `contains_projection` made before it trusted the evidence
/// pass alone: the evidence, then a full decode of the frame.
fn read_projection_by_evidence_then_decode(text: &str) -> bool {
    if envelope_evidence(text).is_ok_and(|evidence| evidence.read_projection) {
        return true;
    }
    decode_json(text).is_ok_and(|value| {
        value
            .get("schema_version")
            .and_then(Value::as_u64)
            .is_some_and(|schema| u8::try_from(schema).is_ok_and(is_projection_schema))
            || value.get("read_projection").is_some()
    })
}

#[test]
fn the_evidence_pass_alone_finds_every_read_projection_a_decode_would() {
    assert!(is_projection_schema(TEXT_FRAME_SCHEMA));
    assert!(is_projection_schema(IMAGE_FRAME_SCHEMA));
    for frame in frames() {
        assert_eq!(
            is_read_projection_frame(&frame),
            read_projection_by_evidence_then_decode(&frame),
            "{frame}"
        );
    }
}

#[test]
fn an_escaped_schema_key_still_counts_toward_a_duplicate_schema() {
    let evidence = envelope_evidence(r#"{"schema_version":3,"schema_version":3}"#).expect("evidence");
    assert!(evidence.duplicate_schema);
}

#[test]
fn the_publication_event_check_is_equality_with_the_literal() {
    let literal = serde_json::json!({"component_publication": {}});
    for event in [
        serde_json::json!({"component_publication": {}}),
        serde_json::json!({"component_publication": {"a": 1}}),
        serde_json::json!({"component_publication": {}, "user": {}}),
        serde_json::json!({"component_publication": null}),
        serde_json::json!({"component_publication": []}),
        serde_json::json!({"user": {}}),
        serde_json::json!({}),
        serde_json::json!("component_publication"),
        Value::Null,
    ] {
        let frame = serde_json::json!({"schema_version": 4, "event": event});
        assert_eq!(
            is_component_publication_event(&frame),
            frame.get("event") == Some(&literal),
            "{frame}"
        );
    }
    assert!(!is_component_publication_event(&serde_json::json!({"seq": 1})));
}
