use buffa::MessageField;
use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;

fn view() -> v1::SavedView {
    v1::SavedView {
        id: "bugs".into(),
        scope: "personal".into(),
        revision: 3,
        created_revision: 2,
        spec: MessageField::some(v1::ViewSpec {
            name: "Bugs".into(),
            query: "is:open".into(),
            layout: "list".into(),
            description: Some("Open bugs".into()),
            icon: Some("b".into()),
            presentation_json: Some("{}".into()),
            filter_json: Some("null".into()),
            inbox: Some(v1::ViewInbox::Assigned.into()),
        }),
    }
}

fn pin() -> v1::ViewPin {
    v1::ViewPin {
        coordinate: "personal/bugs".into(),
        incarnation: 2,
    }
}

fn catalog() -> v1::ViewCatalog {
    v1::ViewCatalog {
        sequence: 3,
        views: vec![view()],
        pins: vec![pin()],
    }
}

#[test]
fn every_event_case_round_trips_with_public_kind_and_protobuf_type() {
    let cases = [
        (
            ViewCatalogEventCase::Saved(Box::new(v1::ViewSaved {
                saved_view: MessageField::some(view()),
            })),
            "view.saved",
            <v1::ViewSaved as buffa::MessageName>::FULL_NAME,
        ),
        (
            ViewCatalogEventCase::Removed(Box::new(v1::ViewRemoved {
                id: "bugs".into(),
                revision: 4,
            })),
            "view.removed",
            <v1::ViewRemoved as buffa::MessageName>::FULL_NAME,
        ),
        (
            ViewCatalogEventCase::PinsReplaced(Box::new(v1::ViewPinsReplaced { pins: vec![pin()] })),
            "view.pins_replaced",
            <v1::ViewPinsReplaced as buffa::MessageName>::FULL_NAME,
        ),
        (
            ViewCatalogEventCase::Imported(Box::new(v1::ViewCatalogImported {
                catalog: MessageField::some(catalog()),
            })),
            "view.imported",
            <v1::ViewCatalogImported as buffa::MessageName>::FULL_NAME,
        ),
    ];
    for (case, kind, full_name) in cases {
        let event = v1::ViewCatalogEvent { event: Some(case) };
        assert_eq!(event.kind(), kind);
        assert_eq!(event.event_type().unwrap(), full_name);
        let encoded = EventEncode::encode(&event).unwrap();
        let decoded = <v1::ViewCatalogEvent as EventDecode>::decode(EventData::new(full_name, &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::ViewCatalogEvent::default();

    assert_eq!(event.kind(), "");
    assert!(matches!(
        EventEncode::encode(&event),
        Err(ViewCatalogEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(ViewCatalogEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::ViewCatalogEvent as EventDecode>::decode(EventData::new("trogonai.board.views.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::ViewCatalogEvent as EventDecode>::decode(EventData::new(
            <v1::ViewSaved as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(ViewCatalogEventPayloadError::Decode(_))
    ));
}

fn state() -> state_v1::ViewCatalogStateSnapshot {
    state_v1::ViewCatalogStateSnapshot {
        catalog: MessageField::some(catalog()),
        initialized: true,
    }
}

#[test]
fn state_snapshot_round_trips_all_values() {
    let state = state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::ViewCatalogStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::ViewCatalogStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::ViewCatalogStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(
        <state_v1::ViewCatalogStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err()
    );
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let encoded = EncodedSnapshot::new(
        "trogonai.board.views.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state().encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::ViewCatalogStateSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
