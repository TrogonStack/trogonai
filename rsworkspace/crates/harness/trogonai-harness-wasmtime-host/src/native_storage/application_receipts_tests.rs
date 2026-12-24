//! Unit tests.

use super::application_receipts::receipts_document;

#[test]
fn the_receipts_document_serializes_to_the_bytes_the_json_macro_produced() {
    let receipts = vec![serde_json::Value::String("a".to_owned()), serde_json::Value::Null];
    let document = receipts_document("root-1", &receipts);
    assert_eq!(
        serde_json::to_string(&document).expect("a document serializes"),
        r#"{"version":1,"root":"root-1","receipts":["a",null]}"#
    );
}
