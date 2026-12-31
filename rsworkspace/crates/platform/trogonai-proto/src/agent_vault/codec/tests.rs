use buffa::{Message, MessageField, MessageName};
use trogon_decider_runtime::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType};

use crate::agent_vault::{
    AgentVaultEventCase, AgentVaultEventPayloadError, VaultUseGrantEventCase, state_v1alpha1, types_v1alpha1, v1alpha1,
};

fn vault_id() -> MessageField<types_v1alpha1::VaultId, buffa::Inline<types_v1alpha1::VaultId>> {
    MessageField::some(types_v1alpha1::VaultId {
        value: "00000000-0000-5000-8000-000000000001".into(),
    })
}

fn grant_id() -> MessageField<types_v1alpha1::GrantId, buffa::Inline<types_v1alpha1::GrantId>> {
    MessageField::some(types_v1alpha1::GrantId {
        value: "00000000-0000-5000-8000-000000000002".into(),
    })
}

#[test]
fn vault_event_roundtrips_through_public_codec() {
    let inner = v1alpha1::AgentVaultClosed { vault_id: vault_id() };
    let expected = inner.encode_to_vec();
    let event = v1alpha1::AgentVaultEvent {
        event: Some(AgentVaultEventCase::from(inner)),
    };

    let encoded = EventEncode::encode(&event).unwrap();
    assert_eq!(encoded, expected);
    assert_eq!(event.event_type().unwrap(), v1alpha1::AgentVaultClosed::FULL_NAME);
    let decoded = <v1alpha1::AgentVaultEvent as EventDecode>::decode(EventData::new(
        v1alpha1::AgentVaultClosed::FULL_NAME,
        &encoded,
    ))
    .unwrap()
    .into_decoded()
    .unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn grant_event_roundtrips_through_public_codec() {
    let inner = v1alpha1::VaultUseGrantRevoked { grant_id: grant_id() };
    let event = v1alpha1::VaultUseGrantEvent {
        event: Some(VaultUseGrantEventCase::from(inner.clone())),
    };
    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = <v1alpha1::VaultUseGrantEvent as EventDecode>::decode(EventData::new(
        v1alpha1::VaultUseGrantRevoked::FULL_NAME,
        &encoded,
    ))
    .unwrap()
    .into_decoded()
    .unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn foreign_event_type_is_skipped() {
    let outcome = <v1alpha1::AgentVaultEvent as EventDecode>::decode(EventData::new("other.Type", &[])).unwrap();
    assert!(matches!(outcome, EventDecodeOutcome::Skipped));
}

#[test]
fn empty_envelope_is_rejected() {
    let event = v1alpha1::AgentVaultEvent { event: None };
    assert!(matches!(
        EventEncode::encode(&event),
        Err(AgentVaultEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(AgentVaultEventPayloadError::MissingEvent)
    ));
}

#[test]
fn state_snapshot_roundtrips() {
    let state = state_v1alpha1::VaultUseGrantState {
        grant_id: grant_id(),
        live: Some(true),
        ..Default::default()
    };
    let bytes = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1alpha1::VaultUseGrantState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&bytes))
            .unwrap();
    assert_eq!(decoded, state);
    assert_eq!(
        <state_v1alpha1::VaultUseGrantState as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        state_v1alpha1::VaultUseGrantState::FULL_NAME
    );
}
