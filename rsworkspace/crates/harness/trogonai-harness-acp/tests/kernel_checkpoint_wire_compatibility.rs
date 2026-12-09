#![allow(clippy::unwrap_used)]
//! The ACP kernel checkpoint envelope format must not drift by accident.

use trogonai_harness_acp::kernel_checkpoint::{self, KernelCheckpointError};
use trogonai_harness_types::ProviderUsage;

fn pinned_checkpoint() -> Vec<u8> {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-0.0.11-checkpoint.json"
    ))
    .unwrap();
    trogonai_harness_text::base64::decode(fixture["checkpoint"].as_str().unwrap()).unwrap()
}

#[test]
fn a_new_checkpoint_starts_with_the_pinned_envelope_magic_and_version() {
    let bytes = kernel_checkpoint::encode(&[], ProviderUsage::default()).unwrap();
    assert_eq!(&bytes[..4], b"TGCP");
    assert_eq!(&bytes[4..8], &[1, 0, 0, 0]);
}

#[test]
fn the_pinned_checkpoint_decodes_to_its_recorded_content() {
    let bytes = pinned_checkpoint();
    assert_eq!(&bytes[..4], b"TGCP");
    let (history, usage) = kernel_checkpoint::decode(&bytes).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].user().unwrap().text, "remember plums");
    assert_eq!(usage.input_tokens, Some(2));
}

#[test]
fn the_pinned_checkpoint_checks_version_reserved_length_and_digest() {
    let bytes = pinned_checkpoint();
    let mut invalid_version = bytes.clone();
    invalid_version[4..6].copy_from_slice(&2_u16.to_le_bytes());
    assert_eq!(
        kernel_checkpoint::decode(&invalid_version),
        Err(KernelCheckpointError::UnsupportedVersion)
    );
    for offset in [0, 6, 8, 12, 44] {
        let mut corrupt = bytes.clone();
        corrupt[offset] ^= 1;
        assert_eq!(
            kernel_checkpoint::decode(&corrupt),
            Err(KernelCheckpointError::Corrupt),
            "byte {offset}"
        );
    }
}

#[test]
fn a_checkpoint_with_a_foreign_magic_is_rejected_as_corrupt() {
    let mut bytes = pinned_checkpoint();
    bytes[..4].copy_from_slice(b"ZZZZ");
    assert_eq!(
        kernel_checkpoint::decode(&bytes).map(|_| ()),
        Err(KernelCheckpointError::Corrupt)
    );
}
