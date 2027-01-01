use super::*;
use board_domain::artifact::{ArtifactKind, NewArtifact, digest::request_fingerprint};
use sha2::{Digest, Sha256};

fn create(kind: ArtifactKind) -> ArtifactRequest {
    ArtifactRequest::Create(NewArtifact {
        kind,
        name: "Notes".to_owned(),
        body: "Body".to_owned(),
    })
}

#[test]
fn request_fingerprint_matches_receipts_stored_before_protobuf() {
    let cases = [
        (
            ArtifactKind::Generic,
            r#"{"Create":{"kind":"generic","name":"Notes","body":"Body"}}"#,
        ),
        (
            ArtifactKind::Link,
            r#"{"Create":{"kind":"link","name":"Notes","body":"Body"}}"#,
        ),
        (
            ArtifactKind::Plan,
            r#"{"Create":{"kind":"plan","name":"Notes","body":"Body"}}"#,
        ),
        (
            ArtifactKind::EmbeddedHtml,
            r#"{"Create":{"kind":"embedded_html","name":"Notes","body":"Body"}}"#,
        ),
    ];

    for (kind, json) in cases {
        let expected: [u8; 32] = Sha256::digest(json.as_bytes()).into();
        assert_eq!(request_fingerprint(&create(kind)).unwrap(), expected, "{json}");
    }
}

#[test]
fn request_fingerprint_distinguishes_differing_requests() {
    assert_ne!(
        request_fingerprint(&create(ArtifactKind::Generic)).unwrap(),
        request_fingerprint(&create(ArtifactKind::Plan)).unwrap()
    );
}
