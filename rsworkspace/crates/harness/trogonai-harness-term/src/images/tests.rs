use super::*;

fn reference() -> artifacts::ArtifactRef {
    artifacts::ArtifactRef {
        id: artifacts::ArtifactId {
            value: "artifact-1-abcd".to_owned(),
        },
        scope_id: artifacts::ArtifactScopeId {
            value: "scope-1".to_owned(),
        },
        format: artifacts::Format::Binary,
        media_type: "image/png".to_owned(),
        byte_length: 68,
        sha256: vec![0xab, 0xcd],
        expires_at_millis: None,
    }
}

#[test]
fn a_captured_artifact_round_trips_through_its_snapshot_locator() {
    let encoded = encode_snapshot(&reference());
    let decoded = decode_snapshot(&encoded).expect("locator");
    let original = reference();
    assert_eq!(decoded.id.value, original.id.value);
    assert_eq!(decoded.scope_id.value, original.scope_id.value);
    assert!(matches!(decoded.format, artifacts::Format::Binary));
    assert_eq!(decoded.media_type, original.media_type);
    assert_eq!(decoded.byte_length, original.byte_length);
    assert_eq!(decoded.sha256, original.sha256);
    assert_eq!(decoded.expires_at_millis, None);
    assert!(decode_snapshot("images/shot.png").is_none());
}

#[test]
fn only_a_path_inside_the_workspace_is_offered_to_the_host() {
    assert_eq!(
        workspace_relative("/workspace", "/workspace/shots/one.png").as_deref(),
        Some("shots/one.png")
    );
    assert_eq!(
        workspace_relative("/workspace", "shots/one.png").as_deref(),
        Some("shots/one.png")
    );
    assert!(workspace_relative("/workspace", "/workspace/../secret.png").is_none());
    assert!(workspace_relative("/workspace", "/other/one.png").is_none());
}
