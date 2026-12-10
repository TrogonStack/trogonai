use super::v1;
use buffa::Message;

fn round_trip<M: Message + PartialEq + std::fmt::Debug>(message: M) {
    assert_eq!(M::decode_from_slice(&message.encode_to_vec()).unwrap(), message);
}

#[test]
fn workflow_events_preserve_their_payloads() {
    round_trip(v1::TaskClaimEvent {
        event: Some(
            v1::ClaimWon {
                attempt: 2,
                thread: "worker-task".into(),
            }
            .into(),
        ),
    });
    round_trip(v1::TaskGraphEvent {
        event: Some(
            v1::TaskRegistered {
                task: "dependent".into(),
                needs: vec!["prerequisite".into()],
                thread_position: 13,
            }
            .into(),
        ),
    });
    round_trip(v1::TaskPlanEvent {
        event: Some(
            v1::TaskPlanRecorded {
                actor: "planner".into(),
                key: "release".into(),
                fingerprint: vec![7; 32],
                threads: vec!["thr-first".into(), "thr-second".into()],
            }
            .into(),
        ),
    });
    round_trip(v1::TaskReactorEvent {
        event: Some(v1::ReactionSettled { source_sequence: 42 }.into()),
    });
}

#[test]
fn task_plan_events_round_trip_through_their_codec() {
    use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventType};

    let event = v1::TaskPlanEvent {
        event: Some(
            v1::TaskPlanRecorded {
                actor: "planner".into(),
                key: "release".into(),
                fingerprint: vec![3; 32],
                threads: vec!["thr-only".into()],
            }
            .into(),
        ),
    };
    let kind = event.event_type().unwrap();
    assert_eq!(kind, "trogonai.board.tasks.v1.TaskPlanRecorded");
    let payload = EventEncode::encode(&event).unwrap();
    let decoded = <v1::TaskPlanEvent as EventDecode>::decode(EventData::new(kind, &payload))
        .unwrap()
        .into_decoded();
    assert_eq!(decoded, Some(event));
}
