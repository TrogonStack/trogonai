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
