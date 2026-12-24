//! Metadata preserves the configured endpoint identity across native resume.
#![allow(clippy::unwrap_used)]
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::session_metadata::{SessionMetadata, decode_session_metadata, encode_session_metadata};
use trogonai_harness_types::{ModelId, ProviderId, SessionId, UnixMillis};

fn metadata() -> SessionMetadata {
    SessionMetadata::new(
        SessionId::new("configured-roundtrip").unwrap(),
        WorkspaceRoot::new("/workspace").unwrap(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(1),
        ModelId::new("configured/model").unwrap(),
    )
}

#[test]
fn supported_writer_preserves_bound_configured_provider_identity() {
    let mut metadata = metadata();
    metadata.provider = trogonai_harness_types::provider::parse_saved(&serde_json::json!({
        "name": "configured", "binding": "ab".repeat(32)
    }))
    .unwrap();
    let encoded = encode_session_metadata(&metadata).unwrap();
    assert_eq!(decode_session_metadata(&encoded).unwrap(), metadata);
}

#[test]
fn unbound_configured_provider_cannot_be_written_or_read() {
    let mut metadata = metadata();
    metadata.provider = ProviderId::parse("configured").unwrap();
    assert!(encode_session_metadata(&metadata).is_err());
    metadata.provider = ProviderId::Gateway;
    let mut encoded: serde_json::Value = serde_json::from_str(&encode_session_metadata(&metadata).unwrap()).unwrap();
    for provider in [
        serde_json::json!("configured"),
        serde_json::json!({"name":"configured", "binding":"invalid"}),
    ] {
        encoded["provider"] = provider;
        assert!(decode_session_metadata(&encoded.to_string()).is_err());
    }
}
