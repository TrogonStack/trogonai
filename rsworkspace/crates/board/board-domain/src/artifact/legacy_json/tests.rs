use super::*;
use crate::artifact::{ArtifactKind, v1};

fn sha(json: &str) -> [u8; 32] {
    Sha256::digest(json.as_bytes()).into()
}

fn content(kind: ArtifactKind, name: &str, body: &str) -> v1::NewArtifact {
    v1::NewArtifact {
        kind,
        name: name.to_owned(),
        body: body.to_owned(),
    }
}

#[test]
fn create_fingerprint_matches_legacy_json_for_every_kind() {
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
        let request = ArtifactRequest::Create(content(kind, "Notes", "Body"));
        assert_eq!(request_fingerprint(&request).unwrap(), sha(json), "{json}");
    }
}

#[test]
fn edit_fingerprints_match_legacy_json() {
    let cases = [
        (
            ArtifactRequest::WithMedia {
                request: Box::new(ArtifactRequest::Update {
                    number: 1,
                    expected: Some(2),
                    patch: ArtifactPatch {
                        name: None,
                        body: Some("Body".to_owned()),
                    },
                }),
                change: MediaChange::Restore(vec![v1::ArtifactMedia {
                    id: "media-1".to_owned(),
                    name: "a.png".to_owned(),
                    content_type: "image/png".to_owned(),
                    size: 4,
                    uploaded_revision: 1,
                }]),
            },
            r#"{"WithMedia":{"request":{"Update":{"number":1,"expected":2,"patch":{"name":null,"body":"Body"}}},"change":{"Restore":[{"id":"media-1","name":"a.png","content_type":"image/png","size":4,"uploaded_revision":1}]}}}"#,
        ),
        (
            ArtifactRequest::WithMedia {
                request: Box::new(ArtifactRequest::Create(content(ArtifactKind::Plan, "Plan", "Body"))),
                change: MediaChange::Attach(vec![Upload {
                    name: "a.png".to_owned(),
                    content: vec![1, 2, 3],
                }]),
            },
            r#"{"WithMedia":{"request":{"Create":{"kind":"plan","name":"Plan","body":"Body"}},"change":{"Attach":[{"name":"a.png","content":"AQID"}]}}}"#,
        ),
        (
            ArtifactRequest::Move {
                number: 2,
                before: None,
                expected_order: "token".to_owned(),
            },
            r#"{"Move":{"number":2,"before":null,"expected_order":"token"}}"#,
        ),
        (
            ArtifactRequest::Delete {
                number: 1,
                expected: Some(3),
            },
            r#"{"Delete":{"number":1,"expected":3}}"#,
        ),
    ];

    for (request, json) in cases {
        assert_eq!(request_fingerprint(&request).unwrap(), sha(json), "{json}");
    }
}

#[test]
fn outputs_digest_matches_legacy_json() {
    let outputs = [
        content(ArtifactKind::Generic, "Notes", "Body"),
        content(ArtifactKind::Link, "Docs", "https://example.com"),
        content(ArtifactKind::Plan, "Plan", "Steps"),
        content(ArtifactKind::EmbeddedHtml, "Page", "<p>x</p>"),
    ];

    assert_eq!(
        outputs_digest(&outputs).unwrap(),
        sha(concat!(
            r#"[{"kind":"generic","name":"Notes","body":"Body"},"#,
            r#"{"kind":"link","name":"Docs","body":"https://example.com"},"#,
            r#"{"kind":"plan","name":"Plan","body":"Steps"},"#,
            r#"{"kind":"embedded_html","name":"Page","body":"<p>x</p>"}]"#
        ))
    );
}

#[test]
fn differing_inputs_produce_differing_digests() {
    let generic = ArtifactRequest::Create(content(ArtifactKind::Generic, "Notes", "Body"));
    let plan = ArtifactRequest::Create(content(ArtifactKind::Plan, "Notes", "Body"));
    let renamed = ArtifactRequest::Create(content(ArtifactKind::Generic, "Other", "Body"));

    assert_ne!(
        request_fingerprint(&generic).unwrap(),
        request_fingerprint(&plan).unwrap()
    );
    assert_ne!(
        request_fingerprint(&generic).unwrap(),
        request_fingerprint(&renamed).unwrap()
    );
    assert_ne!(
        outputs_digest(&[content(ArtifactKind::Generic, "Notes", "Body")]).unwrap(),
        outputs_digest(&[content(ArtifactKind::Plan, "Notes", "Body")]).unwrap()
    );
    assert_ne!(
        outputs_digest(&[content(ArtifactKind::Generic, "Notes", "Body")]).unwrap(),
        outputs_digest(&[content(ArtifactKind::Generic, "Notes", "Other")]).unwrap()
    );
}
