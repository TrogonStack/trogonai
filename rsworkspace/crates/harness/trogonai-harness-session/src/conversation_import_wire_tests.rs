use super::*;

#[test]
fn v4_absent_and_empty_external_have_distinct_frozen_encodings() {
    for text in [
        r#"{"protocol":"canonical_checkpoint_import_controls_resources_v4","session_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","phase":"capturing","original_metadata":{"kind":"absent"},"old_archive":null,"new_archive":null,"staging_ownership":"Unclaimed","metadata":{"original":"Absent","staging":null,"live":null},"permissions":{"original":"Absent","staging":null,"live":null},"recovery":{"original":"Absent","staging":null,"live":null},"resource":null}"#,
        r#"{"protocol":"canonical_checkpoint_import_controls_resources_v4","session_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","phase":"capturing","original_metadata":{"kind":"external","witness":{"bytes":0,"checksum":[227,176,196,66,152,252,28,20,154,251,244,200,153,111,185,36,39,174,65,228,100,155,147,76,164,149,153,27,120,82,184,85]}},"old_archive":null,"new_archive":null,"staging_ownership":"Unclaimed","metadata":{"original":{"Present":{"bytes":0,"checksum":[227,176,196,66,152,252,28,20,154,251,244,200,153,111,185,36,39,174,65,228,100,155,147,76,164,149,153,27,120,82,184,85]}},"staging":null,"live":null},"permissions":{"original":"Absent","staging":null,"live":null},"recovery":{"original":"Absent","staging":null,"live":null},"resource":null}"#,
    ] {
        let intent = decode(text.as_bytes()).expect("the exact V4 wire fixture");
        assert_eq!(encode(&intent).unwrap(), text.as_bytes());
    }
}

#[test]
fn actual_v3_encoding_is_preserved_and_rejects_v4_resource_targets() {
    let original = include_bytes!("../tests/fixtures/import_v3_capturing112.json");
    let intent = decode(original).expect("the actual retained V3 intent");
    assert_eq!(encode(&intent).unwrap(), original);
    let mut value: serde_json::Value = serde_json::from_slice(original).unwrap();
    let witness = value["metadata"]["original"]["Present"].clone();
    value["resource"] = serde_json::json!({"target":"metadata_preimage","expected":witness});
    assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
}
