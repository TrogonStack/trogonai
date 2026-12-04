//! Unit tests.

use serde_json::json;

use super::application::{create_receipt, managed_receipt};

#[test]
fn a_create_receipt_serializes_to_the_bytes_the_json_macro_produced() {
    let receipt = create_receipt(
        "op-1",
        "child-1",
        "abc123".to_owned(),
        json!({"name":"worker"}),
        json!({"model":"m"}),
        json!("ask"),
    );
    assert_eq!(
        serde_json::to_string(&receipt).expect("a receipt serializes"),
        r#"{"kind":"create","operation":"op-1","child":"child-1","fingerprint":"abc123","arguments":{"name":"worker"},"defaults":{"model":"m"},"permission_mode":"ask"}"#
    );
}

#[test]
fn a_managed_receipt_serializes_to_the_bytes_the_json_macro_produced() {
    let receipt = managed_receipt("op-2", "child-2", json!({"parent":"root"}), json!("registry text"));
    assert_eq!(
        serde_json::to_string(&receipt).expect("a receipt serializes"),
        r#"{"kind":"managed","operation":"op-2","child":"child-2","startup":{"parent":"root"},"registry":"registry text"}"#
    );
}
