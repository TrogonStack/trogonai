use super::*;
use serde_json::json;

#[test]
fn context_identifiers_and_digests_enforce_their_wire_bounds() {
    for field in [ContextField::Producer, ContextField::Model] {
        let mut value = json!({});
        value[field.name()] = json!("a".repeat(field.max_bytes()));
        assert!(CheckpointContext::from_json(&value).is_ok());
        value[field.name()] = json!("a".repeat(field.max_bytes() + 1));
        assert_eq!(
            CheckpointContext::from_json(&value),
            Err(KernelCheckpointError::TooLarge)
        );
        for invalid in ["", "has spaces", "line\nbreak", "\u{0}", "é"] {
            value[field.name()] = json!(invalid);
            assert_eq!(
                CheckpointContext::from_json(&value),
                Err(KernelCheckpointError::Invalid)
            );
        }
    }
    assert!(ToolSchemaDigest::from_hex(&"a".repeat(64)).is_ok());
    assert_eq!(
        ToolSchemaDigest::from_hex(&"a".repeat(65)),
        Err(KernelCheckpointError::TooLarge)
    );
    for invalid in ["a".repeat(63), "A".repeat(64), "g".repeat(64), "é".repeat(32)] {
        assert_eq!(
            ToolSchemaDigest::from_hex(&invalid),
            Err(KernelCheckpointError::Invalid)
        );
    }
}

#[test]
fn context_comparison_reports_only_known_changed_fields() {
    let saved = CheckpointContext::from_json(&json!({
        "producer": "trogonai-acp/older", "model": "vendor/old", "tool_schema_digest": "a".repeat(64),
    }))
    .unwrap();
    let current = CheckpointContext::from_json(&json!({
        "producer": "trogonai-acp/newer", "model": "vendor/new", "tool_schema_digest": "b".repeat(64),
    }))
    .unwrap();
    assert_eq!(saved.compare(&saved), ContextComparison::Match);
    assert_eq!(
        saved.compare(&current),
        ContextComparison::Mismatch(vec![
            ContextField::Producer,
            ContextField::ToolSchema,
            ContextField::Model
        ])
    );
    assert_eq!(
        CheckpointContext::default().compare(&current),
        ContextComparison::Unavailable
    );
    let partial = CheckpointContext {
        model: current.model.clone(),
        ..CheckpointContext::default()
    };
    assert_eq!(partial.compare(&current), ContextComparison::Match);
    assert_eq!(
        saved.compare(&partial),
        ContextComparison::Mismatch(vec![ContextField::Model])
    );
}

fn spec(name: &str, schema: Value) -> ToolSpec {
    ToolSpec {
        name: trogonai_harness_types::ToolName::new(name).unwrap(),
        description: "lookup".into(),
        input_schema: schema,
        risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
        permission_category: None,
    }
}

#[test]
fn tool_schema_digest_ignores_order_but_detects_descriptor_changes() {
    let left = vec![
        spec(
            "a",
            json!({"type":"object", "properties":{"a":{"type":"string"},"b":{"type":"number"}}}),
        ),
        spec("b", json!({})),
    ];
    let right = vec![
        spec("b", json!({})),
        spec(
            "a",
            json!({"properties":{"b":{"type":"number"},"a":{"type":"string"}}, "type":"object"}),
        ),
    ];
    let digest = ToolSchemaDigest::of_specs(left.clone()).unwrap();
    assert_eq!(digest, ToolSchemaDigest::of_specs(right).unwrap());
    let mut changed = left;
    changed[0].input_schema["properties"]["a"]["type"] = json!("boolean");
    assert_ne!(digest, ToolSchemaDigest::of_specs(changed.clone()).unwrap());
    changed.remove(0);
    assert_ne!(digest, ToolSchemaDigest::of_specs(changed).unwrap());
}

#[test]
fn context_json_has_the_exact_bytes_the_json_macro_produced() {
    let digest = ToolSchemaDigest::of_specs(Vec::new()).unwrap();
    let context = CheckpointContext {
        producer: Some(CheckpointProducer::new("p-1").unwrap()),
        tool_schema_digest: Some(digest),
        model: Some(CheckpointModel::new("m-1").unwrap()),
    };
    assert_eq!(
        context.to_json().to_string(),
        format!(
            r#"{{"producer":"p-1","tool_schema_digest":"{}","model":"m-1"}}"#,
            digest.hex()
        )
    );
    assert_eq!(CheckpointContext::default().to_json().to_string(), "{}");
    assert_eq!(
        ContextComparison::Mismatch(vec![ContextField::Model, ContextField::Producer])
            .to_json(None, &CheckpointContext::default())
            .to_string(),
        r#"{"status":"mismatch","changed":["model","producer"],"saved":null,"current":{}}"#
    );
    assert_eq!(
        ContextComparison::Match
            .to_json(Some(&context), &CheckpointContext::default())
            .to_string()
            .replace(&digest.hex(), "D"),
        r#"{"status":"match","changed":[],"saved":{"producer":"p-1","tool_schema_digest":"D","model":"m-1"},"current":{}}"#
    );
}
