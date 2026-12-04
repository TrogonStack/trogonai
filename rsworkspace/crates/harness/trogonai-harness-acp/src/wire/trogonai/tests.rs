use serde_json::json;

use super::*;

#[test]
fn an_extension_member_is_found_only_under_meta_trogonai() {
    let params = json!({"_meta": {"trogonai": {"operationId": "op"}}});
    assert_eq!(meta_field(Some(&params), OPERATION_ID), Some(&json!("op")));
    assert!(carries_operation_id(Some(&params)));

    for without in [
        json!({"_meta": {"trogonai": {}}}),
        json!({"_meta": {"other": {"operationId": "op"}}}),
        json!({"operationId": "op"}),
        json!({"_meta": ["trogonai"]}),
    ] {
        assert!(!carries_operation_id(Some(&without)), "{without}");
    }
    assert!(!carries_operation_id(None));
}

#[test]
fn libtrogonai_params_must_be_a_json_object() {
    let object = json!({"sessionId": "sess-1"});
    assert_eq!(parse_libtrogonai_params(Some(&object)), Ok(&object));

    for refused in [None, Some(json!([])), Some(json!("sess-1"))] {
        assert_eq!(
            parse_libtrogonai_params(refused.as_ref()),
            Err(InvalidLibtrogonaiParamsError),
            "{refused:?}"
        );
    }
}
