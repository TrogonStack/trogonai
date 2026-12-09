use buffa::MessageField;
use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;

fn bound() -> v1::RequestBound {
    v1::RequestBound {
        thread: "thr-1".into(),
        reply: Some("msg-1".into()),
        fingerprint: vec![7; 32],
        imported: true,
    }
}

#[test]
fn every_event_case_round_trips_with_public_kind_and_protobuf_type() {
    let cases = [(
        RequestEventCase::Bound(Box::new(bound())),
        "request.bound",
        <v1::RequestBound as buffa::MessageName>::FULL_NAME,
    )];
    for (case, kind, full_name) in cases {
        let event = v1::RequestEvent { event: Some(case) };
        assert_eq!(event.kind(), kind);
        assert_eq!(event.event_type().unwrap(), full_name);
        let encoded = EventEncode::encode(&event).unwrap();
        let decoded = <v1::RequestEvent as EventDecode>::decode(EventData::new(full_name, &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::RequestEvent::default();

    assert_eq!(event.kind(), "");
    assert!(matches!(
        EventEncode::encode(&event),
        Err(RequestEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(RequestEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::RequestEvent as EventDecode>::decode(EventData::new("trogonai.board.requests.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::RequestEvent as EventDecode>::decode(EventData::new(
            <v1::RequestBound as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(RequestEventPayloadError::Decode(_))
    ));
}

fn state() -> state_v1::RequestStateSnapshot {
    state_v1::RequestStateSnapshot {
        binding: MessageField::some(bound()),
    }
}

#[test]
fn state_snapshot_round_trips_all_values() {
    let state = state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::RequestStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::RequestStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::RequestStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(
        <state_v1::RequestStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err()
    );
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let encoded = EncodedSnapshot::new(
        "trogonai.board.requests.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state().encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::RequestStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
