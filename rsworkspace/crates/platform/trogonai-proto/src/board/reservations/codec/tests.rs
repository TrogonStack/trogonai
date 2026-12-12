use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType,
};

use super::*;

fn reserved() -> v1::ReservationEvent {
    v1::ReservationEvent {
        event: Some(
            v1::Reserved {
                owner: "thr-1".to_owned(),
                fingerprint: None,
            }
            .into(),
        ),
    }
}

#[test]
fn reserved_round_trips_with_its_public_kind() {
    let event = reserved();

    assert_eq!(event.kind(), "reservation.reserved");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::Reserved as buffa::MessageName>::FULL_NAME
    );

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = <v1::ReservationEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
        .unwrap()
        .into_decoded()
        .unwrap();

    assert_eq!(decoded, event);
}

#[test]
fn released_round_trips_with_its_public_kind() {
    let event = v1::ReservationEvent {
        event: Some(
            v1::Released {
                owner: "thr-1".to_owned(),
            }
            .into(),
        ),
    };

    assert_eq!(event.kind(), "reservation.released");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::Released as buffa::MessageName>::FULL_NAME
    );

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = <v1::ReservationEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
        .unwrap()
        .into_decoded()
        .unwrap();

    assert_eq!(decoded, event);
}

#[test]
fn shared_round_trips_with_its_public_kind() {
    let event = v1::ReservationEvent {
        event: Some(
            v1::Shared {
                owner: "thr-1".to_owned(),
            }
            .into(),
        ),
    };

    assert_eq!(event.kind(), "reservation.shared");
    assert_eq!(
        event.event_type().unwrap(),
        <v1::Shared as buffa::MessageName>::FULL_NAME
    );

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = <v1::ReservationEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded))
        .unwrap()
        .into_decoded()
        .unwrap();

    assert_eq!(decoded, event);
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::ReservationEvent::default();

    assert!(matches!(
        EventEncode::encode(&event),
        Err(ReservationEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(ReservationEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::ReservationEvent as EventDecode>::decode(EventData::new("trogonai.board.reservations.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::ReservationEvent as EventDecode>::decode(EventData::new(
            <v1::Reserved as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(ReservationEventPayloadError::Decode(_))
    ));
}

#[test]
fn state_snapshot_round_trips_with_its_generated_type_name() {
    let state = state_v1::ReservationStateSnapshot {
        provisional: Default::default(),
        settled: Vec::new(),
        owner: Some("thr-1".to_owned()),
        fingerprint: None,
    };

    assert_eq!(
        <state_v1::ReservationStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::ReservationStateSnapshot as buffa::MessageName>::FULL_NAME
    );

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::ReservationStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(
        <state_v1::ReservationStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err()
    );
}
