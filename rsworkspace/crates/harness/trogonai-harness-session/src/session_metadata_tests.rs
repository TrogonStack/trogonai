use super::*;

fn sample() -> SessionMetadata {
    SessionMetadata::new(
        SessionId::new("s1").expect("a session name"),
        WorkspaceRoot::new("/work").expect("a project directory"),
        WorkspaceRoot::new("/work").expect("a project directory"),
        UnixMillis::new(10),
        ModelId::new("rust/test1").expect("a model name"),
    )
}

#[test]
fn metadata_reads_back_as_the_metadata_that_was_written() {
    let metadata = sample();
    let encoded = encode_session_metadata(&metadata).expect("metadata trogonai can write");
    assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
}

#[test]
fn metadata_says_whether_its_provider_was_chosen_for_the_session() {
    // Metadata written before sessions recorded a provider always names
    // the gateway, so the name alone is not a choice.
    let unrecorded = encode_session_metadata(&sample()).expect("metadata encodes");
    assert!(!unrecorded.contains("provider_recorded"));
    assert!(
        !decode_session_metadata(&unrecorded)
            .expect("metadata decodes")
            .provider_recorded
    );

    let mut metadata = sample();
    metadata.provider = ProviderId::Codex;
    metadata.provider_recorded = true;
    let encoded = encode_session_metadata(&metadata).expect("metadata encodes");
    assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
}

#[test]
fn metadata_title_origin_roundtrips_without_rejecting_unknown_rust_fields() {
    let mut metadata = sample();
    metadata.title = Some("Untitled session".to_owned());
    metadata.title_origin = Some(TitleOrigin::User);
    let encoded = encode_session_metadata(&metadata).expect("metadata encodes");
    let value: Value = serde_json::from_str(&encoded).expect("valid json");
    let mut object = value.as_object().expect("metadata object").clone();
    object.insert("future_rust_field".to_owned(), Value::Bool(true));
    let with_unknown_field = Value::Object(object).to_string();

    assert_eq!(decode_session_metadata(&with_unknown_field), Ok(metadata));
}

#[test]
fn legacy_metadata_without_title_origin_remains_readable() {
    let mut metadata = sample();
    metadata.title = Some("Untitled session".to_owned());
    let mut legacy = metadata.clone();
    legacy.title = None;
    let mut object: Map<String, Value> =
        serde_json::from_str(&encode_session_metadata(&legacy).expect("legacy metadata encodes"))
            .expect("legacy metadata object");
    object.insert("title".to_owned(), Value::String("Untitled session".to_owned()));
    let encoded = Value::Object(object).to_string();

    assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
}

#[test]
fn metadata_versions_four_through_seven_decode_and_six_stops_before_seven() {
    for version in SESSION_METADATA_SCHEMA_VERSION..=CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION {
        let mut metadata = sample();
        metadata.schema_version = version;
        let encoded = encode_session_metadata(&metadata).expect("admitted metadata");
        assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
        let schema_six_reader =
            (SESSION_METADATA_SCHEMA_VERSION..=COMPATIBILITY_TOTALS_METADATA_SCHEMA_VERSION).contains(&version);
        assert_eq!(
            schema_six_reader,
            version != CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION
        );
    }
}

#[test]
fn metadata_written_under_another_schema_is_refused() {
    let mut metadata = sample();
    metadata.schema_version = SESSION_METADATA_SCHEMA_VERSION - 1;
    assert_eq!(
        encode_session_metadata(&metadata),
        Err(SessionMetadataError::UnsupportedSchema)
    );
}

#[test]
fn metadata_with_a_title_longer_than_the_ceiling_is_refused() {
    let mut metadata = sample();
    metadata.title = Some("x".repeat(MAX_SESSION_TITLE_BYTES + 1));
    assert_eq!(encode_session_metadata(&metadata), Err(SessionMetadataError::Invalid));
}

#[test]
fn metadata_bytes_past_the_ceiling_are_refused() {
    assert_eq!(
        decode_session_metadata(&"x".repeat(MAX_SESSION_METADATA_BYTES + 1)),
        Err(SessionMetadataError::TooLarge)
    );
}

#[test]
fn a_schema_number_cannot_select_the_logical_result_reader() {
    let mut metadata = sample();
    metadata.schema_version = crate::logical_read::METADATA_SCHEMA;
    assert_eq!(
        encode_session_metadata(&metadata),
        Err(SessionMetadataError::UnsupportedSchema)
    );
}

#[test]
fn logical_result_metadata_requires_its_exact_reader_marker() {
    let mut metadata = sample();
    metadata.require_read_projection();
    let encoded = encode_session_metadata(&metadata).expect("admitted reader transition");
    assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
    let value: Value = serde_json::from_str(&encoded).unwrap();
    let mut missing = value.clone();
    missing.as_object_mut().unwrap().remove("read_projection");
    assert_eq!(
        decode_session_metadata(&missing.to_string()),
        Err(SessionMetadataError::UnsupportedSchema)
    );
    for marker in [
        Value::Null,
        Value::Bool(true),
        Value::String("logical-read-v3".to_owned()),
    ] {
        let mut unknown = value.clone();
        unknown["read_projection"] = marker;
        assert_eq!(
            decode_session_metadata(&unknown.to_string()),
            Err(SessionMetadataError::UnsupportedSchema)
        );
    }
}

#[test]
fn text_reader_requirement_roundtrips_and_cannot_be_lowered_to_read_only() {
    let mut metadata = sample();
    metadata.require_text_projection();
    let encoded = encode_session_metadata(&metadata).unwrap();
    assert_eq!(decode_session_metadata(&encoded), Ok(metadata.clone()));
    let value: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(value["read_projection"], "logical-read-v2");
    metadata.require_read_projection();
    assert_eq!(encode_session_metadata(&metadata).unwrap(), encoded);
}

#[test]
fn future_metadata_retains_unsupported_schema_with_a_known_projection_marker() {
    let mut metadata = sample();
    metadata.require_read_projection();
    let encoded = encode_session_metadata(&metadata).expect("admitted reader transition");
    assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
    let mut future: Value = serde_json::from_str(&encoded).unwrap();
    future["schema_version"] = Value::from(99_u8);
    assert_eq!(
        decode_session_metadata(&future.to_string()),
        Err(SessionMetadataError::UnsupportedSchema)
    );
}

#[test]
fn known_metadata_with_a_reserved_projection_marker_remains_invalid() {
    let metadata = sample();
    assert_eq!(metadata.schema_version, SESSION_METADATA_SCHEMA_VERSION);
    let encoded = encode_session_metadata(&metadata).expect("ordinary supported metadata");
    assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
    let mut malformed: Value = serde_json::from_str(&encoded).unwrap();
    malformed["read_projection"] = Value::String("logical-read-v1".to_owned());
    assert_eq!(
        decode_session_metadata(&malformed.to_string()),
        Err(SessionMetadataError::Invalid)
    );
}

#[test]
fn a_duplicated_logical_reader_marker_cannot_be_normalized_into_support() {
    let mut metadata = sample();
    metadata.require_read_projection();
    let encoded = encode_session_metadata(&metadata).expect("actual supported marked metadata");
    assert_eq!(decode_session_metadata(&encoded), Ok(metadata));
    let marker = r#""read_projection":"logical-read-v1""#;
    assert_eq!(encoded.matches(marker).count(), 1);
    for duplicate in [
        r#""read_projection":"logical-read-v2","read_projection":"logical-read-v1""#,
        r#""read_projection":"logical-read-v1","read_projection":"logical-read-v2""#,
    ] {
        let ambiguous = encoded.replacen(marker, duplicate, 1);
        assert_eq!(
            decode_session_metadata(&ambiguous),
            Err(SessionMetadataError::Invalid),
            "duplicate reader requirements are malformed in either order"
        );
    }
}

#[test]
fn complete_tool_memory_requires_an_authentic_marker_independent_of_projection() {
    let mut metadata = sample();
    metadata.schema_version = TOOL_MEMORY_METADATA_SCHEMA_VERSION;
    assert_eq!(
        encode_session_metadata(&metadata),
        Err(SessionMetadataError::UnsupportedSchema)
    );
    metadata.require_tool_memory();
    let original = encode_session_metadata(&metadata).unwrap();
    assert_eq!(decode_session_metadata(&original), Ok(metadata.clone()));
    assert!(metadata.read_projection.is_none());
    let mut raw: Value = serde_json::from_str(&original).unwrap();
    raw.as_object_mut().unwrap().remove("tool_memory");
    assert_eq!(
        decode_session_metadata(&raw.to_string()),
        Err(SessionMetadataError::UnsupportedSchema)
    );
    for marker in [
        Value::Null,
        Value::Bool(true),
        Value::String("tool-memory-v2".to_owned()),
    ] {
        let mut raw: Value = serde_json::from_str(&original).unwrap();
        raw["tool_memory"] = marker;
        assert_eq!(
            decode_session_metadata(&raw.to_string()),
            Err(SessionMetadataError::UnsupportedSchema)
        );
    }
    let known = "\"tool_memory\":\"tool-memory-v1\"";
    for duplicate in [
        "\"tool_memory\":\"tool-memory-v2\",\"tool_memory\":\"tool-memory-v1\"",
        "\"tool_memory\":\"tool-memory-v1\",\"tool_memory\":\"tool-memory-v2\"",
    ] {
        let wire = original.replacen(known, duplicate, 1);
        assert_ne!(wire, original);
        assert_eq!(decode_session_metadata(&wire), Err(SessionMetadataError::Invalid));
    }
    metadata.require_text_projection();
    metadata.require_tool_memory();
    metadata.require_read_projection();
    assert_eq!(metadata.schema_version, TOOL_MEMORY_METADATA_SCHEMA_VERSION);
    assert!(metadata.read_projection.unwrap().supports_text());
    assert_eq!(
        decode_session_metadata(&encode_session_metadata(&metadata).unwrap()),
        Ok(metadata)
    );
    let mut reserved = sample();
    let mut raw: Value = serde_json::from_str(&encode_session_metadata(&reserved).unwrap()).unwrap();
    raw["tool_memory"] = Value::String("tool-memory-v1".to_owned());
    assert_eq!(
        decode_session_metadata(&raw.to_string()),
        Err(SessionMetadataError::Invalid)
    );
    reserved.tool_memory = Some(ToolMemoryRequirement(()));
    assert_eq!(
        encode_session_metadata(&reserved),
        Err(SessionMetadataError::UnsupportedSchema)
    );
}
