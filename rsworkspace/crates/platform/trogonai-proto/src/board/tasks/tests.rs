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
    round_trip(v1::TaskReactorEvent {
        event: Some(v1::ReactionSettled { source_sequence: 42 }.into()),
    });
}
