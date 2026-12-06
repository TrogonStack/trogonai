use super::*;

#[test]
fn object_key_order_is_canonical() {
    let mode = ModeId::new("agent").expect("mode");
    let left = serde_json::json!({"prompt":[],"_meta":{"trogonai":{"operationId":"r-turn"}}});
    let right: Value =
        serde_json::from_str(r#"{"_meta":{"trogonai":{"operationId":"r-turn"}},"prompt":[]}"#).expect("json");
    assert_eq!(
        prompt_operation(ProtocolVersion::V1, Some(&left), &mode, PermissionMode::Ask),
        prompt_operation(ProtocolVersion::V1, Some(&right), &mode, PermissionMode::Ask)
    );
}

#[test]
fn a_version_two_prompt_names_its_operation_by_its_idempotency_key() {
    let key = |raw: serde_json::Value| {
        prompt_operation_id(
            ProtocolVersion::V2,
            Some(&serde_json::json!({"prompt": [], "idempotencyKey": raw})),
        )
    };
    let spaced = key(serde_json::json!("retry me please")).expect("a key with spaces");
    assert!(spaced.is_some());
    assert_eq!(spaced, key(serde_json::json!("retry me please")).expect("same key"));
    assert_ne!(spaced, key(serde_json::json!("Retry me please")).expect("case counts"));
    assert_eq!(key(serde_json::Value::Null), Ok(None));
    assert_eq!(
        prompt_operation_id(ProtocolVersion::V2, Some(&serde_json::json!({"prompt": []}))),
        Ok(None)
    );
    assert!(
        key(serde_json::json!("x".repeat(255)))
            .expect("the longest key")
            .is_some()
    );
}

#[test]
fn a_malformed_idempotency_key_is_refused_rather_than_ignored() {
    for raw in [
        serde_json::json!(""),
        serde_json::json!("x".repeat(256)),
        serde_json::json!(7),
        serde_json::json!({"key": "x"}),
    ] {
        assert!(
            prompt_operation_id(
                ProtocolVersion::V2,
                Some(&serde_json::json!({"prompt": [], "idempotencyKey": raw}))
            )
            .is_err(),
            "{raw}"
        );
    }
}

#[test]
fn each_revision_reads_only_its_own_operation_member() {
    let both = serde_json::json!({
        "prompt": [],
        "idempotencyKey": "v2-key",
        "_meta": {"trogonai": {"operationId": "v1-op"}}
    });
    assert_eq!(
        prompt_operation_id(ProtocolVersion::V1, Some(&both))
            .expect("valid")
            .map(|id| id.as_str().to_owned()),
        Some("v1-op".to_owned())
    );
    assert_ne!(
        prompt_operation_id(ProtocolVersion::V2, Some(&both)).expect("valid"),
        prompt_operation_id(ProtocolVersion::V1, Some(&both)).expect("valid")
    );
}
