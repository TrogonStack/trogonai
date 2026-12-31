use buffa::{Message, MessageName};
use trogon_decider_runtime::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode};

use crate::{TaskEventCase, TaskEventPayloadError, state_v1alpha1, v1alpha1};

fn bound() -> v1alpha1::TaskEvent {
    v1alpha1::TaskEvent {
        event: Some(TaskEventCase::from(v1alpha1::TaskThreadBound {
            task_id: "task-1".into(),
            thread_id: "thread-1".into(),
        })),
    }
}

#[test]
fn an_event_round_trips_through_the_public_codec() {
    let event = bound();
    let encoded = EventEncode::encode(&event).unwrap();
    assert_eq!(event.event_type().unwrap(), v1alpha1::TaskThreadBound::FULL_NAME);
    let decoded =
        <v1alpha1::TaskEvent as EventDecode>::decode(EventData::new(v1alpha1::TaskThreadBound::FULL_NAME, &encoded))
            .unwrap()
            .into_decoded()
            .unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn an_event_type_of_another_stream_is_skipped() {
    let outcome = <v1alpha1::TaskEvent as EventDecode>::decode(EventData::new("other.Event", &[])).unwrap();
    assert!(matches!(outcome, EventDecodeOutcome::Skipped));
}

#[test]
fn an_empty_envelope_does_not_encode() {
    let empty = v1alpha1::TaskEvent::default();
    assert!(matches!(
        EventEncode::encode(&empty),
        Err(TaskEventPayloadError::MissingEvent)
    ));
    let _ = bound().encode_to_vec();
}

#[test]
fn a_state_snapshot_round_trips() {
    let state = state_v1alpha1::TaskState {
        identity: buffa::MessageField::some(v1alpha1::TaskIdentity {
            id: "tsk_0190b6a0-0000-7000-8000-000000000001".into(),
            key: "scheduled-task:one".into(),
            version: v1alpha1::TaskIdentityVersion::TASK_IDENTITY_VERSION_V1.into(),
        }),
        run_count: Some(3),
        ..Default::default()
    };
    let payload = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1alpha1::TaskState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&payload)).unwrap();
    assert_eq!(decoded, state);
}
