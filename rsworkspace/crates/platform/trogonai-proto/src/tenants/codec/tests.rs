use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;

fn option(id: &str, name: &str) -> v1::OptionDefinition {
    v1::OptionDefinition {
        id: id.into(),
        name: name.into(),
        description: "option description".into(),
        color: "ff9900".into(),
        retired: false,
    }
}

fn definition() -> v1::Definition {
    let field_kind = v1::FieldKind {
        kind: Some(v1::__buffa::oneof::field_kind::Kind::SingleSelect(Box::new(
            v1::OptionsField {
                options: vec![
                    option("opt_00000000000000000000000005", "High"),
                    option("opt_00000000000000000000000006", "Normal"),
                ],
            },
        ))),
    };
    v1::Definition {
        id: "def_00000000000000000000000002".into(),
        name: "Priority".into(),
        description: "Tenant priority".into(),
        revision: 2,
        retired: false,
        kind: Some(v1::__buffa::oneof::definition::Kind::Field(Box::new(
            v1::FieldDefinition {
                kind: field_kind.into(),
                visibility: v1::Visibility::VISIBILITY_RESTRICTED.into(),
                pinned_type_ids: vec!["def_00000000000000000000000001".into()],
                pin_untyped: true,
            },
        ))),
    }
}

fn event() -> v1::TenantDefinitionsEvent {
    v1::TenantDefinitionsEvent {
        event: Some(TenantDefinitionsEventCase::DefinitionChanged(Box::new(
            v1::DefinitionChanged {
                id: "def_00000000000000000000000002".into(),
                revision: 2,
                definition: definition().into(),
            },
        ))),
    }
}

fn starter_initialized_event() -> v1::TenantDefinitionsEvent {
    v1::TenantDefinitionsEvent {
        event: Some(TenantDefinitionsEventCase::StarterInitialized(Box::new(
            v1::StarterInitialized {},
        ))),
    }
}

#[test]
fn event_round_trips_with_public_kind_and_protobuf_type() {
    let event = event();

    assert_eq!(event.kind(), "tenant.issue_definition_changed");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::DefinitionChanged as buffa::MessageName>::FULL_NAME
    );

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded =
        <v1::TenantDefinitionsEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();

    assert_eq!(decoded, event);
}

#[test]
fn starter_initialized_round_trips_with_public_kind_and_protobuf_type() {
    let event = starter_initialized_event();

    assert_eq!(event.kind(), "tenant.issue_defaults_initialized");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::StarterInitialized as buffa::MessageName>::FULL_NAME
    );

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded =
        <v1::TenantDefinitionsEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();

    assert_eq!(decoded, event);
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::TenantDefinitionsEvent::default();

    assert!(matches!(
        EventEncode::encode(&event),
        Err(TenantDefinitionsEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(TenantDefinitionsEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::TenantDefinitionsEvent as EventDecode>::decode(EventData::new("trogonai.board.tenants.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::TenantDefinitionsEvent as EventDecode>::decode(EventData::new(
            <v1::DefinitionChanged as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(TenantDefinitionsEventPayloadError::Decode(_))
    ));
}

fn state() -> state_v1::TenantDefinitionsStateSnapshot {
    state_v1::TenantDefinitionsStateSnapshot {
        entries: vec![state_v1::DefinitionEntry {
            id: "def_00000000000000000000000002".into(),
            definition: definition().into(),
        }],
        revisions: vec![
            state_v1::RevisionEntry {
                id: "def_00000000000000000000000002".into(),
                revision: 2,
            },
            state_v1::RevisionEntry {
                id: "def_00000000000000000000000003".into(),
                revision: 3,
            },
        ],
        removed_options: vec![state_v1::RemovedOptionsEntry {
            id: "def_00000000000000000000000002".into(),
            option_ids: vec!["opt_00000000000000000000000004".into()],
        }],
        starter_initialized: true,
    }
}

#[test]
fn state_snapshot_round_trips_all_values() {
    let state = state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::TenantDefinitionsStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::TenantDefinitionsStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::TenantDefinitionsStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(
        <state_v1::TenantDefinitionsStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0"))
            .is_err()
    );
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let encoded = EncodedSnapshot::new(
        "trogonai.board.tenants.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state().encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::TenantDefinitionsStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
