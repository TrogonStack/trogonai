use buffa::MessageField;
use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;
use crate::board::v1 as board_v1;

fn owner() -> v1::HandleOwner {
    v1::HandleOwner {
        board: "ops".into(),
        owner: MessageField::some(board_v1::Owner {
            principal: MessageField::some(board_v1::Principal {
                kind: Some(board_v1::__buffa::oneof::principal::Kind::Person(Box::new(
                    board_v1::PrincipalId { value: "user-1".into() },
                ))),
            }),
            github: MessageField::none(),
            profile: Some("maintainer".into()),
            delegated_cap: MessageField::some(board_v1::Permissions {
                permissions: vec![board_v1::Permission::Read.into()],
            }),
            delegated_until: Some(42),
        }),
    }
}

#[test]
fn every_event_case_round_trips_with_public_kind_and_protobuf_type() {
    let cases = [
        (
            HandleEventCase::Reserved(Box::new(v1::HandleReserved {
                owner: MessageField::some(owner()),
                imported: true,
            })),
            "handle.reserved",
            <v1::HandleReserved as buffa::MessageName>::FULL_NAME,
        ),
        (
            HandleEventCase::Released(Box::new(v1::HandleReleased {
                owner: MessageField::some(owner()),
            })),
            "handle.released",
            <v1::HandleReleased as buffa::MessageName>::FULL_NAME,
        ),
    ];
    for (case, kind, full_name) in cases {
        let event = v1::HandleEvent { event: Some(case) };
        assert_eq!(event.kind(), kind);
        assert_eq!(event.event_type().unwrap(), full_name);
        let encoded = EventEncode::encode(&event).unwrap();
        let decoded = <v1::HandleEvent as EventDecode>::decode(EventData::new(full_name, &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::HandleEvent::default();

    assert_eq!(event.kind(), "");
    assert!(matches!(
        EventEncode::encode(&event),
        Err(HandleEventPayloadError::MissingEvent)
    ));
    assert!(matches!(event.event_type(), Err(HandleEventPayloadError::MissingEvent)));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::HandleEvent as EventDecode>::decode(EventData::new("trogonai.board.handles.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::HandleEvent as EventDecode>::decode(EventData::new(
            <v1::HandleReserved as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(HandleEventPayloadError::Decode(_))
    ));
}

fn state() -> state_v1::HandleStateSnapshot {
    state_v1::HandleStateSnapshot {
        owner: MessageField::some(owner()),
        initialized: true,
    }
}

#[test]
fn state_snapshot_round_trips_all_values() {
    let state = state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::HandleStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::HandleStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::HandleStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(<state_v1::HandleStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err());
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let encoded = EncodedSnapshot::new(
        "trogonai.board.handles.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state().encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::HandleStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
