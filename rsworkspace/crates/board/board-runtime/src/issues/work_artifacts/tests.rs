use super::*;
use sha2::{Digest, Sha256};

fn output(kind: ArtifactKind, body: &str) -> NewArtifact {
    NewArtifact {
        kind,
        name: "Notes".to_owned(),
        body: body.to_owned(),
    }
}

#[test]
fn outputs_digest_matches_completions_stored_before_protobuf() {
    let cases = [
        (
            ArtifactKind::Generic,
            r#"[{"kind":"generic","name":"Notes","body":"Body"}]"#,
        ),
        (ArtifactKind::Link, r#"[{"kind":"link","name":"Notes","body":"Body"}]"#),
        (ArtifactKind::Plan, r#"[{"kind":"plan","name":"Notes","body":"Body"}]"#),
        (
            ArtifactKind::EmbeddedHtml,
            r#"[{"kind":"embedded_html","name":"Notes","body":"Body"}]"#,
        ),
    ];

    for (kind, json) in cases {
        let expected: [u8; 32] = Sha256::digest(json.as_bytes()).into();
        assert_eq!(outputs_digest(&[output(kind, "Body")]).unwrap(), expected, "{json}");
    }
}

#[test]
fn outputs_digest_distinguishes_differing_outputs() {
    assert_ne!(
        outputs_digest(&[output(ArtifactKind::Generic, "Body")]).unwrap(),
        outputs_digest(&[output(ArtifactKind::Generic, "Other")]).unwrap()
    );
}
