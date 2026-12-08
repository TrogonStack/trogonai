use super::*;

#[test]
fn only_legacy_event_types_take_the_json_path() {
    let payload =
        br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Deleted":{"number":1,"revision":2}}}"#;

    assert!(decode_event(<v1::ArtifactEvent as buffa::MessageName>::FULL_NAME, payload).is_none());
    assert!(decode_event("issue.transfer_fence", payload).is_none());
    assert!(decode_event("issue.artifact_deleted", payload).is_some_and(|decoded| decoded.is_ok()));
}

#[test]
fn legacy_saved_revision_decides_created_or_updated() {
    let created = br#"{"issue_id":"issue-1","actor":"actor","receipt":null,"outcome":{"Saved":{"id":"art-1","number":1,"issue_id":"issue-1","revision":1,"creator":"actor","updated_by":"actor","created_at_ms":10,"updated_at_ms":10,"kind":"generic","name":"Notes","body":"Body"}}}"#;

    assert!(decode_event("issue.artifact_created", created).is_some_and(|decoded| decoded.is_ok()));
    assert!(matches!(
        decode_event("issue.artifact_updated", created),
        Some(Err(LegacyArtifactEventError::KindMismatch {
            decoded: "issue.artifact_created",
            ..
        }))
    ));
}

#[test]
fn legacy_kind_spellings_match_the_stored_json() {
    let kinds = [
        (ArtifactKind::Generic, "\"generic\"", v1::ArtifactKind::Generic),
        (ArtifactKind::Link, "\"link\"", v1::ArtifactKind::Link),
        (ArtifactKind::Plan, "\"plan\"", v1::ArtifactKind::Plan),
        (
            ArtifactKind::EmbeddedHtml,
            "\"embedded_html\"",
            v1::ArtifactKind::EmbeddedHtml,
        ),
    ];

    for (legacy, json, generated) in kinds {
        assert_eq!(serde_json::to_string(&legacy).unwrap(), json);
        assert_eq!(ArtifactKind::from(generated), legacy);
        assert_eq!(v1::ArtifactKind::from(legacy), generated);
    }
}
