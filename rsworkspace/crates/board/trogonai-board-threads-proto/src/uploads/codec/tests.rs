use buffa::MessageField;
use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;
use crate::threads::v1::Attachment;
use trogonai_board_proto::v1::{__buffa::oneof::principal::Kind as PrincipalKind, Principal, PrincipalId};

fn started() -> v1::UploadStarted {
    v1::UploadStarted {
        attachment: MessageField::some(Attachment {
            id: "att-1".into(),
            name: "report.txt".into(),
            content_type: "text/plain".into(),
            size: 4,
            ..Default::default()
        }),
        uploader: MessageField::some(Principal {
            kind: Some(PrincipalKind::Person(Box::new(PrincipalId { value: "owner".into() }))),
        }),
        proof: vec![7; 32],
        expires_at: 1_800,
    }
}

fn selected() -> v1::PayloadSelected {
    v1::PayloadSelected {
        object_key: "brd/direct/att-1/obj".into(),
    }
}

fn finished() -> v1::UploadFinished {
    v1::UploadFinished {
        object_key: "brd/direct/att-1/obj".into(),
    }
}

#[test]
fn every_event_case_round_trips_with_public_kind_and_protobuf_type() {
    let cases = [
        (
            UploadEventCase::Started(Box::new(started())),
            "upload.started",
            <v1::UploadStarted as buffa::MessageName>::FULL_NAME,
        ),
        (
            UploadEventCase::Selected(Box::new(selected())),
            "upload.payload_selected",
            <v1::PayloadSelected as buffa::MessageName>::FULL_NAME,
        ),
        (
            UploadEventCase::Finished(Box::new(finished())),
            "upload.finished",
            <v1::UploadFinished as buffa::MessageName>::FULL_NAME,
        ),
    ];
    for (case, kind, full_name) in cases {
        let event = v1::UploadEvent { event: Some(case) };
        assert_eq!(event.kind(), kind);
        assert_eq!(event.event_type().unwrap(), full_name);
        let encoded = EventEncode::encode(&event).unwrap();
        let decoded = <v1::UploadEvent as EventDecode>::decode(EventData::new(full_name, &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::UploadEvent::default();

    assert_eq!(event.kind(), "");
    assert!(matches!(
        EventEncode::encode(&event),
        Err(UploadEventPayloadError::MissingEvent)
    ));
    assert!(matches!(event.event_type(), Err(UploadEventPayloadError::MissingEvent)));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::UploadEvent as EventDecode>::decode(EventData::new("trogonai.board.uploads.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::UploadEvent as EventDecode>::decode(EventData::new(
            <v1::UploadStarted as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(UploadEventPayloadError::Decode(_))
    ));
}

fn state() -> state_v1::UploadStateSnapshot {
    state_v1::UploadStateSnapshot {
        ticket: MessageField::some(started()),
        object_key: Some("brd/direct/att-1/obj".into()),
        finished: true,
    }
}

#[test]
fn state_snapshot_round_trips_all_values() {
    let state = state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::UploadStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::UploadStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::UploadStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(<state_v1::UploadStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err());
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let encoded = EncodedSnapshot::new(
        "trogonai.board.uploads.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state().encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::UploadStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
