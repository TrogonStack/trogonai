use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

use super::*;

#[test]
fn kernel_checkpoint_round_trips_history_and_usage() {
    let history = [HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("hello"),
        "world",
    )))];
    let usage = ProviderUsage {
        input_tokens: Some(3),
        output_tokens: Some(2),
        ..ProviderUsage::default()
    };
    let bytes = encode(&history, usage).expect("encode");
    let decoded = decode(&bytes).expect("decode");
    assert_eq!(decoded.history.len(), 1);
    let HistoryTurn::Assistant(turn) = &decoded.history[0] else {
        panic!("assistant turn");
    };
    assert_eq!(turn.user.text, "hello");
    assert_eq!(turn.assistant, "world");
    assert_eq!(decoded.usage.input_tokens, Some(3));
    assert_eq!(decoded.usage.output_tokens, Some(2));
}

#[test]
fn kernel_checkpoint_rejects_corruption_and_unsupported_versions() {
    let bytes = encode(&[], ProviderUsage::default()).expect("encode");

    let mut corrupt = bytes.clone();
    if let Some(last) = corrupt.last_mut() {
        *last ^= 1;
    }
    assert_eq!(decode(&corrupt), Err(CheckpointError::CorruptCheckpoint));

    let mut unsupported = bytes;
    unsupported[4..6].copy_from_slice(&(VERSION + 1).to_le_bytes());
    assert_eq!(decode(&unsupported), Err(CheckpointError::UnsupportedCheckpointVersion));
}
