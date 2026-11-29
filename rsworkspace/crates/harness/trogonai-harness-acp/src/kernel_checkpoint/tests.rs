use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

use super::*;
use crate::checkpoint_context::ContextField;

fn sample_history() -> Vec<HistoryTurn> {
    vec![HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("hello"),
        "world",
    )))]
}

#[test]
fn kernel_checkpoint_round_trips_history_and_usage() {
    let history = sample_history();
    let usage = ProviderUsage {
        input_tokens: Some(3),
        output_tokens: Some(2),
        ..ProviderUsage::default()
    };
    let bytes = encode(&history, usage).expect("a small checkpoint");
    let (decoded_history, decoded_usage) = decode(&bytes).expect("round trip");
    assert_eq!(decoded_history.len(), 1);
    assert_eq!(decoded_usage.input_tokens, Some(3));
}

#[test]
fn corruption_and_unsupported_versions_are_refused() {
    let bytes = encode(&[], ProviderUsage::default()).expect("empty checkpoint");
    let mut corrupt = bytes.clone();
    *corrupt.last_mut().expect("non-empty") ^= 1;
    assert_eq!(decode(&corrupt), Err(KernelCheckpointError::Corrupt));

    let mut unsupported = bytes;
    unsupported[4..6].copy_from_slice(&(VERSION + 1).to_le_bytes());
    assert_eq!(decode(&unsupported), Err(KernelCheckpointError::UnsupportedVersion));
}

#[test]
fn prior_published_checkpoint_decodes_without_context() {
    let fixture: Value = serde_json::from_str(include_str!("../../tests/fixtures/kernel-checkpoint-v1.json")).unwrap();
    let decoded = decode_base64_with_context(fixture["checkpoint"].as_str().unwrap()).unwrap();
    assert!(decoded.context.is_none());
    assert_eq!(decoded.history.len(), 2);
    assert_eq!(decoded.usage.input_tokens, Some(2));
    let HistoryTurn::Assistant(turn) = &decoded.history[0] else {
        panic!("assistant turn")
    };
    assert_eq!(turn.user.text, "remember plums");
}

#[test]
fn optional_context_round_trips_and_remains_readable_by_the_prior_kernel_codec() {
    let context = CheckpointContext::from_json(&serde_json::json!({
        "producer":"trogonai-acp/0.0.1", "model":"vendor/model", "tool_schema_digest":"a".repeat(64),
    }))
    .unwrap();
    let history = sample_history();
    let bytes = encode_with_context(&history, ProviderUsage::default(), Some(&context)).unwrap();
    assert_eq!(decode_with_context(&bytes).unwrap().context, Some(context));
    assert_eq!(decode(&bytes).unwrap().0, history);
    assert_eq!(
        trogonai_harness_agent::kernel_checkpoint::decode(&bytes)
            .unwrap()
            .history,
        history
    );
    let bytes = encode_with_context(&[], ProviderUsage::default(), Some(&CheckpointContext::default())).unwrap();
    assert_eq!(
        decode_with_context(&bytes).unwrap().context,
        Some(CheckpointContext::default())
    );
}

fn with_raw_context(context: Value) -> Vec<u8> {
    let bytes = encode(&[], ProviderUsage::default()).unwrap();
    let mut payload: Value = serde_json::from_slice(&bytes[HEADER_BYTES..]).unwrap();
    payload["context"] = context;
    let payload = serde_json::to_vec(&payload).unwrap();
    let mut out = bytes[..HEADER_BYTES].to_vec();
    out[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    out[12..HEADER_BYTES].copy_from_slice(&Sha256::digest(&payload));
    out.extend(payload);
    out
}

#[test]
fn malformed_context_and_credential_fields_are_rejected_even_with_valid_checksums() {
    for context in [
        Value::Null,
        serde_json::json!([]),
        serde_json::json!("metadata"),
        serde_json::json!({"producer":null}),
        serde_json::json!({"model":3}),
        serde_json::json!({"tool_schema_digest":"bad"}),
        serde_json::json!({"model":""}),
        serde_json::json!({"api_key":"secret"}),
        serde_json::json!({"authorization":"secret"}),
        serde_json::json!({"credentials":{"token":"secret"}}),
        serde_json::json!({"session_grants":[]}),
    ] {
        let bytes = with_raw_context(context);
        assert_eq!(decode_with_context(&bytes), Err(KernelCheckpointError::Invalid));
        assert_eq!(decode(&bytes), Err(KernelCheckpointError::Invalid));
    }
}

#[test]
fn oversized_context_is_rejected_within_an_otherwise_valid_checkpoint() {
    for field in [ContextField::Producer, ContextField::ToolSchema, ContextField::Model] {
        let mut context = serde_json::json!({});
        context[field.name()] = serde_json::json!("a".repeat(field.max_bytes() + 1));
        let bytes = with_raw_context(context);
        assert!(bytes.len() < MAX_CHECKPOINT_BYTES);
        assert_eq!(decode_with_context(&bytes), Err(KernelCheckpointError::TooLarge));
    }
}

#[test]
fn optional_context_is_covered_by_the_checkpoint_checksum() {
    let context = CheckpointContext::from_json(&serde_json::json!({"model":"vendor/model"})).unwrap();
    let mut bytes = encode_with_context(&[], ProviderUsage::default(), Some(&context)).unwrap();
    let at = bytes
        .windows(b"vendor/model".len())
        .position(|window| window == b"vendor/model")
        .unwrap();
    bytes[at] = b'x';
    assert_eq!(decode_with_context(&bytes), Err(KernelCheckpointError::Corrupt));
}

#[test]
fn oversized_base64_is_rejected_before_decoding() {
    assert_eq!(
        decode_base64_with_context(&"a".repeat(MAX_CHECKPOINT_BYTES.div_ceil(3) * 4 + 1)),
        Err(KernelCheckpointError::TooLarge)
    );
}
