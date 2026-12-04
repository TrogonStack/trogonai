//! Byte-equality tests for the JSON documents `child-output` prints.

use trogonai_harness_host::ExitStatus;
use trogonai_harness_host_native::child_output::durable::{ChildOutputId, OutputReceipt};
use trogonai_harness_types::ContentHash;

use super::{Error, Projection, error_document, receipt, status_json};

#[test]
fn receipt_serializes_to_the_bytes_the_json_macro_produced() {
    let patch = ContentHash::of(b"patch");
    let evidence = ContentHash::of(b"evidence");
    let value = receipt(&OutputReceipt {
        id: ChildOutputId::new("out-1").unwrap(),
        patch_digest: patch,
        evidence_digest: evidence,
    });

    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        format!(r#"{{"id":"out-1","patch_digest":"{patch}","evidence_digest":"{evidence}"}}"#)
    );
}

#[test]
fn projection_serializes_to_the_bytes_the_json_macro_produced() {
    let mut remaining = 3;
    let projection = Projection::new(b"abcdef", &mut remaining);

    assert_eq!(
        serde_json::to_string(&projection.json()).unwrap(),
        r#"{"encoding":"base64","data":"YWJj","total_bytes":6,"shown_bytes":3,"truncated":true}"#
    );
}

#[test]
fn exit_status_serializes_to_the_bytes_the_json_macro_produced() {
    assert_eq!(
        serde_json::to_string(&status_json(&ExitStatus::Code(7))).unwrap(),
        r#"{"code":7}"#
    );
    assert_eq!(
        serde_json::to_string(&status_json(&ExitStatus::Signal(9))).unwrap(),
        r#"{"signal":9}"#
    );
}

#[test]
fn error_document_serializes_to_the_bytes_the_json_macro_produced() {
    assert_eq!(
        serde_json::to_string(&error_document(&Error::Output).json).unwrap(),
        r#"{"kind":"child_output_error","error":"output_unavailable","message":"child output could not be written to the selected output stream"}"#
    );
}
