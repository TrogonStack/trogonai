use trogon_decider::{DecisionError, evaluate_decision};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode};

use super::*;
use crate::thread::{ActorProfile, Content};
use trogonai_proto::board::v1 as board_v1;

const STREAM: &str = "slack_inbound.brd-1.thr-1";

fn origin(message: &str) -> SlackImportOrigin {
    SlackImportOrigin {
        channel: "support:C0123ABC".into(),
        thread: "support:C0123ABC:1730000000.000001".into(),
        message: message.into(),
    }
}

fn received(id: &str, message: &str) -> ReplyReceived {
    ReplyReceived {
        id: id.into(),
        reply: SlackReply {
            thread: "thr-1".into(),
            key: "support".into(),
            origin: origin(message).into(),
            author: "support:user:U1".into(),
            display: ActorProfile {
                name: "Ada".into(),
                ..Default::default()
            }
            .into(),
            content: Content {
                markdown: format!("reply {message}"),
                ..Default::default()
            }
            .into(),
        }
        .into(),
        owner: board_v1::Owner::default().into(),
        channel: board_v1::ChannelPath {
            value: "support".into(),
        }
        .into(),
    }
}

fn receive(id: &str, message: &str) -> ReceiveSlackReply {
    ReceiveSlackReply {
        stream_id: STREAM.into(),
        received: received(id, message),
        enforce_capacity: true,
    }
}

fn settle(id: &str) -> SettleSlackReply {
    SettleSlackReply {
        stream_id: STREAM.into(),
        id: id.into(),
        outcome: SettleOutcome::SETTLE_OUTCOME_IMPORTED,
        reason: String::new(),
    }
}

fn decide_error<C: Decider<State = SlackInboundState, Event = SlackInboundEvent, DecideError = SlackInboundError>>(
    state: C::State,
    command: &C,
) -> SlackInboundError {
    match evaluate_decision(state, command) {
        Err(DecisionError::Decide(error)) => error,
        Err(DecisionError::Evolve(_)) => panic!("expected a decide error, got an evolve error"),
        Ok(_) => panic!("expected a decide error"),
    }
}

fn apply<C: Decider<State = SlackInboundState, Event = SlackInboundEvent>>(
    state: SlackInboundState,
    command: &C,
) -> SlackInboundState
where
    C::DecideError: std::fmt::Debug,
{
    evaluate_decision(state, command).map_err(|_| "decision").unwrap().0
}

#[test]
fn receive_records_a_reply_once_by_origin() {
    let state = apply(SlackInboundState::default(), &receive("a", "1730000000.000002"));

    assert_eq!(state.pending().len(), 1);
    assert_eq!(
        decide_error(state.clone(), &receive("b", "1730000000.000002")),
        SlackInboundError::AlreadyRecorded
    );
    let state = apply(state, &settle("a"));
    assert_eq!(
        decide_error(state, &receive("c", "1730000000.000002")),
        SlackInboundError::AlreadyRecorded
    );
}

#[test]
fn receive_rejects_a_reused_id_with_another_origin() {
    let state = apply(SlackInboundState::default(), &receive("a", "1730000000.000002"));

    assert_eq!(
        decide_error(state, &receive("a", "1730000000.000003")),
        SlackInboundError::DuplicateId
    );
}

#[test]
fn settle_happens_exactly_once() {
    let state = apply(SlackInboundState::default(), &receive("a", "1730000000.000002"));
    let state = apply(state, &settle("a"));

    assert!(state.pending().is_empty());
    assert_eq!(state.settled("a"), Some(SettleOutcome::SETTLE_OUTCOME_IMPORTED));
    assert_eq!(
        decide_error(state.clone(), &settle("a")),
        SlackInboundError::AlreadySettled
    );
    assert_eq!(decide_error(state, &settle("missing")), SlackInboundError::Unknown);
}

#[test]
fn pending_replies_stay_in_arrival_order() {
    let state = apply(SlackInboundState::default(), &receive("a", "1730000000.000002"));
    let state = apply(state, &receive("b", "1730000000.000003"));
    let state = apply(state, &settle("a"));
    let state = apply(state, &receive("c", "1730000000.000004"));

    let ids: Vec<_> = state.pending().iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, ["b", "c"]);
}

#[test]
fn receive_rejects_a_full_thread_queue() {
    let mut state = SlackInboundState::default();
    for index in 0..MAX_PENDING_PER_THREAD {
        state = apply(state, &receive(&format!("r{index}"), &format!("1730000000.{index:06}")));
    }

    assert_eq!(
        decide_error(state.clone(), &receive("over", "1730000001.000000")),
        SlackInboundError::Full
    );
    assert_eq!(
        decide_error(state.clone(), &receive("dup", "1730000000.000000")),
        SlackInboundError::AlreadyRecorded
    );
    let drained = ReceiveSlackReply {
        enforce_capacity: false,
        ..receive("legacy", "1730000002.000000")
    };
    assert_eq!(apply(state, &drained).pending().len(), MAX_PENDING_PER_THREAD + 1);
}

#[test]
fn receive_rejects_a_thread_queue_over_the_byte_budget() {
    let mut big = receive("big", "1730000000.000002");
    if let Some(content) = big
        .received
        .reply
        .as_option_mut()
        .and_then(|reply| reply.content.as_option_mut())
    {
        content.markdown = "x".repeat(MAX_THREAD_QUEUE_BYTES);
    }

    assert_eq!(
        decide_error(SlackInboundState::default(), &big),
        SlackInboundError::Full
    );
}

#[test]
fn receive_rejects_a_reply_without_origin() {
    let mut command = receive("a", "");

    assert_eq!(
        decide_error(SlackInboundState::default(), &command),
        SlackInboundError::Invalid("reply origin")
    );
    command.received.id = String::new();
    assert_eq!(
        decide_error(SlackInboundState::default(), &command),
        SlackInboundError::Invalid("reply identity")
    );
}

#[test]
fn settle_rejects_an_unspecified_outcome() {
    let state = apply(SlackInboundState::default(), &receive("a", "1730000000.000002"));
    let mut command = settle("a");
    command.outcome = SettleOutcome::SETTLE_OUTCOME_UNSPECIFIED;

    assert_eq!(
        decide_error(state, &command),
        SlackInboundError::Invalid("settle outcome")
    );
}

#[test]
fn evolve_rejects_duplicate_history() {
    let event = SlackInboundEvent {
        event: Some(SlackInboundEventCase::ReplyReceived(Box::new(received(
            "a",
            "1730000000.000002",
        )))),
    };
    let state = SlackInboundState::default().evolve(&event).unwrap();

    assert!(state.evolve(&event).is_err());
}

#[test]
fn state_snapshot_round_trips() {
    let state = apply(SlackInboundState::default(), &receive("a", "1730000000.000002"));
    let state = apply(state, &receive("b", "1730000000.000003"));
    let state = apply(state, &settle("a"));

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded = <SlackInboundState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}
