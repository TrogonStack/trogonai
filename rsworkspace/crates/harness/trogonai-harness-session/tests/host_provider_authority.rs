//! Host provider binding and saved authority contract.
#![allow(clippy::unwrap_used)]

use serde_json::Value;
use trogonai_harness_session::durable_state_codec::{parse_recovery_checkpoint, recovery_checkpoint_json};
use trogonai_harness_session::{RecoveryCheckpoint, parse_turn_authority};
use trogonai_harness_types::{ContentHash, CredentialAuthority, CredentialSource};

fn saved_evidence() -> RecoveryCheckpoint {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
    ))
    .unwrap();
    let mut checkpoint = parse_recovery_checkpoint(&fixture["plain"]["events"][0]["data"]).unwrap();
    checkpoint.authority.credential_source = Some(CredentialSource::HostManaged);
    // Static saved evidence, never a freshly admitted provider or current authority.
    let digest = ContentHash::parse("cb2b33c161ec034f11559066fbe4643904d2e8272a46f30945d271f87e6f9c8d").unwrap();
    checkpoint.authority.credential_identity =
        Some(serde_json::from_value::<CredentialAuthority>(serde_json::to_value(digest).unwrap()).unwrap());
    checkpoint
}

#[test]
fn bound_host_checkpoint_roundtrips_without_teaching_generic_or_legacy_parsers_the_source() {
    let checkpoint = saved_evidence();
    let encoded = recovery_checkpoint_json(&checkpoint);
    assert!(encoded["version"].as_u64().unwrap() >= 3);
    let authority = &encoded["authority"];
    assert_eq!(authority["credential_source"], "host_managed_bound_v1");
    let mut keys = authority
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(keys, ["credential_identity", "credential_source", "model", "provider"]);
    assert_eq!(parse_recovery_checkpoint(&encoded).unwrap(), checkpoint);
    assert!(parse_turn_authority(authority).is_err());
    assert!("host_managed".parse::<CredentialSource>().is_err());
    assert!("host_managed_bound_v1".parse::<CredentialSource>().is_err());
}

#[test]
fn bound_source_discriminator_never_admits_a_generic_slot_missing_identity_or_raw_host_source() {
    let encoded = recovery_checkpoint_json(&saved_evidence());
    let mut missing = encoded.clone();
    missing["authority"]["credential_identity"] = Value::Null;
    assert!(parse_recovery_checkpoint(&missing).is_err());
    let mut slot = encoded.clone();
    slot["authority"]["credential_identity"] = Value::String(
        CredentialAuthority::derive(CredentialSource::HostManaged, None)
            .unwrap()
            .digest()
            .to_string(),
    );
    assert!(parse_recovery_checkpoint(&slot).is_err());
    let mut raw_host = encoded;
    raw_host["authority"]["credential_source"] = Value::String("host_managed".to_owned());
    assert!(parse_recovery_checkpoint(&raw_host).is_err());
}
