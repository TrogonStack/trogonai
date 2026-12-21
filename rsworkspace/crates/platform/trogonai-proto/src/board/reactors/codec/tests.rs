use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType,
};

use super::*;

#[test]
fn every_event_case_round_trips_with_its_protobuf_type() {
    let cases = [
        (
            ReactorEventCase::Issued(Box::new(v1::CommandIssued {
                lane: "hook.7".into(),
                after: "c1".into(),
                step: "c2".into(),
                command: v1::ReactorCommand::REACTOR_COMMAND_DELIVER_EVENT.into(),
                command_id: "c2".into(),
                failures: 1,
                attempt: "01jd0000000000000000000001".into(),
                lease_until_ms: 60_000,
                retry_floor: 0,
            })),
            <v1::CommandIssued as buffa::MessageName>::FULL_NAME,
        ),
        (
            ReactorEventCase::Settled(Box::new(v1::StepSettled {
                lane: "hook.7".into(),
                step: "c2".into(),
                outcome: v1::StepOutcome::STEP_OUTCOME_DELIVERED.into(),
                attempt: "01jd0000000000000000000001".into(),
            })),
            <v1::StepSettled as buffa::MessageName>::FULL_NAME,
        ),
        (
            ReactorEventCase::Failed(Box::new(v1::StepFailed {
                lane: "hook.7".into(),
                step: "c2".into(),
                failures: 2,
                next_at_ms: 9,
                attempt: "01jd0000000000000000000001".into(),
            })),
            <v1::StepFailed as buffa::MessageName>::FULL_NAME,
        ),
    ];
    for (case, full_name) in cases {
        let event = v1::ReactorEvent { event: Some(case) };
        assert_eq!(event.event_type().unwrap(), full_name);
        let encoded = EventEncode::encode(&event).unwrap();
        let decoded = <v1::ReactorEvent as EventDecode>::decode(EventData::new(full_name, &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::ReactorEvent::default();
    assert!(matches!(
        EventEncode::encode(&event),
        Err(ReactorEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(ReactorEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::ReactorEvent as EventDecode>::decode(EventData::new("trogonai.board.reactors.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn state_snapshot_round_trips_and_names_its_type() {
    let state = state_v1::ReactorStateSnapshot {
        lanes: vec![state_v1::LaneState {
            lane: "sch-1".into(),
            settled: buffa::MessageField::some(state_v1::SettledStep {
                step: "5".into(),
                outcome: v1::StepOutcome::STEP_OUTCOME_DELIVERED.into(),
            }),
            ..Default::default()
        }],
    };
    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::ReactorStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();
    assert_eq!(decoded, state);
    assert_eq!(
        <state_v1::ReactorStateSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::ReactorStateSnapshot as buffa::MessageName>::FULL_NAME
    );
}

/// Encodes the length-delimited and varint fields of a message, the way a writer that predates
/// later fields left them.
fn wire(strings: &[(u8, &str)], varints: &[(u8, u8)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (field, value) in strings {
        bytes.extend_from_slice(&[field << 3 | 2, u8::try_from(value.len()).unwrap()]);
        bytes.extend_from_slice(value.as_bytes());
    }
    for (field, value) in varints {
        bytes.extend_from_slice(&[field << 3, *value]);
    }
    bytes
}

#[test]
fn a_command_issued_before_attempts_existed_decodes_with_an_empty_lapsed_attempt() {
    let issued = wire(&[(1, "hook.7"), (2, "c1"), (3, "c2"), (5, "c2")], &[(4, 1), (6, 2)]);
    let name = <v1::CommandIssued as buffa::MessageName>::FULL_NAME;
    let decoded = <v1::ReactorEvent as EventDecode>::decode(EventData::new(name, &issued))
        .unwrap()
        .into_decoded()
        .unwrap();
    let Some(ReactorEventCase::Issued(issued)) = decoded.event else {
        panic!("expected a command issued event");
    };
    assert_eq!((issued.step.as_str(), issued.failures), ("c2", 2));
    assert_eq!((issued.attempt.as_str(), issued.lease_until_ms), ("", 0));

    let failed = wire(&[(1, "hook.7"), (2, "c2")], &[(3, 1), (4, 9)]);
    let name = <v1::StepFailed as buffa::MessageName>::FULL_NAME;
    let decoded = <v1::ReactorEvent as EventDecode>::decode(EventData::new(name, &failed))
        .unwrap()
        .into_decoded()
        .unwrap();
    let Some(ReactorEventCase::Failed(failed)) = decoded.event else {
        panic!("expected a step failed event");
    };
    assert_eq!((failed.next_at_ms, failed.attempt.as_str()), (9, ""));

    let pending = wire(&[(1, "c2"), (3, "c2")], &[(2, 1), (4, 0)]);
    let pending = <state_v1::PendingCommand as buffa::Message>::decode_from_slice(&pending).unwrap();
    assert_eq!((pending.attempt.as_str(), pending.lease_until_ms), ("", 0));
}
