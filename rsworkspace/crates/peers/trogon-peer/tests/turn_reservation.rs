#![allow(clippy::unwrap_used)]
mod support;
use support::*;
use trogon_decider::{Decider, WritePrecondition, evaluate_decision};
use trogon_peer::*;
use trogonai_proto::peers::{PeerEventCase, v1alpha1 as proto};

fn prepared_singleton() -> PeerState {
    run(inbox(&[0], 1), &prepare(&[0], 20, 3))
}

fn prepared_reply() -> PeerState {
    let reply = SendMessage::new(
        identity("sender").owner().clone(),
        reference("sender", 1),
        IdempotencyKey::new("reply_key").unwrap(),
        MessageId::new("reply_message").unwrap(),
        identity("recipient").peer_id().clone(),
        CollaborationRef::new("collaboration").unwrap(),
        content(1, 2),
        Some(MessageId::new("message_0").unwrap()),
        time(1),
    );
    let sender = run(enrolled("sender", 0), &reply);
    let reply_evidence =
        AcceptedMessage::from_sender_history(&sender, &MessageId::new("reply_message").unwrap()).unwrap();
    let recipient = run(enrolled("recipient", 0), &IntakeMessage::new(reply_evidence, time(2)));
    let plan = TrustedBatchPlan::from_renderer(vec![MessageId::new("reply_message").unwrap()], 20).unwrap();
    run(
        recipient,
        &PrepareBatch::new(
            identity("recipient").owner().clone(),
            reference("recipient", 1),
            BatchId::new("batch").unwrap(),
            plan,
            time(3),
        ),
    )
}

#[test]
fn reserve_turn_admits_sequential_attempts_under_stream_unchanged() {
    assert_eq!(MANAGED_TURN_LIMIT, 3);
    assert_eq!(ReserveTurn::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    let mut state = prepared_singleton();
    assert_eq!(state.turn_attempts("message_0"), 0);
    for (seconds, attempt) in [(4, 1), (5, 2), (6, 3)] {
        let (next, events) = evaluate_decision(state.clone(), &reserve("message_0", seconds)).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events.iter().next().unwrap().event,
            Some(PeerEventCase::PeerTurnReserved(ref reserved))
                if reserved.message_id.as_deref() == Some("message_0")
                    && reserved.batch_id.as_deref() == Some("batch")
                    && reserved.attempt == Some(attempt)
        ));
        assert_eq!(next.turn_attempts("message_0"), attempt);
        state = next;
    }
    assert_eq!(error(state, &reserve("message_0", 7)), MessageError::TurnLimit);
}

#[test]
fn reserve_turn_admits_a_prepared_reply_singleton() {
    let state = prepared_reply();
    assert!(
        state
            .inbox
            .iter()
            .any(|entry| entry.message.message_id.as_deref() == Some("reply_message")
                && entry.message.reply_to_message_id.as_deref() == Some("message_0"))
    );
    let reserved = run(state, &reserve("reply_message", 4));
    assert_eq!(reserved.turn_attempts("reply_message"), 1);
}

#[test]
fn turn_attempts_survive_attachment_replacement_across_generations() {
    let mut state = prepared_singleton();
    state = run(state, &reserve("message_0", 4));
    state = run(state, &reserve("message_0", 5));
    assert_eq!(state.turn_attempts("message_0"), 2);
    state = run(
        state,
        &Detach::new(
            identity("recipient").owner().clone(),
            reference("recipient", 1),
            time(6),
        ),
    );
    state = run(
        state,
        &Attach::new(
            identity("recipient"),
            ConnectorId::new("connector").unwrap(),
            CollaborationRef::new("collaboration").unwrap(),
            time(7),
        ),
    );
    assert_eq!(state.attachment.attachment_ref.generation, Some(2));
    assert_eq!(state.turn_attempts("message_0"), 2);
    let reserved = ReserveTurn::new(
        identity("recipient").owner().clone(),
        reference("recipient", 2),
        MessageId::new("message_0").unwrap(),
        time(8),
    );
    let state = run(state, &reserved);
    assert_eq!(state.turn_attempts("message_0"), 3);
    assert_eq!(
        error(
            state,
            &ReserveTurn::new(
                identity("recipient").owner().clone(),
                reference("recipient", 2),
                MessageId::new("message_0").unwrap(),
                time(9),
            )
        ),
        MessageError::TurnLimit
    );
}

#[test]
fn human_wait_and_managed_reply_block_reservation() {
    let mut waiting = prepared_singleton();
    waiting.condition = Some(proto::PeerCondition::PEER_CONDITION_APPROVAL.into());
    assert_eq!(
        error(waiting, &reserve("message_0", 4)),
        MessageError::DeferPresentation
    );

    let mut replied = prepared_singleton();
    let managed = SendMessage::new(
        identity("recipient").owner().clone(),
        reference("recipient", 1),
        IdempotencyKey::new("managed-reply-message_0").unwrap(),
        MessageId::new("managed_reply").unwrap(),
        identity("sender").peer_id().clone(),
        CollaborationRef::new("collaboration").unwrap(),
        content(1, 3),
        Some(MessageId::new("message_0").unwrap()),
        time(4),
    );
    replied = run(replied, &managed);
    assert_eq!(
        error(replied, &reserve("message_0", 5)),
        MessageError::InvalidTransition
    );
}

#[test]
fn malformed_turn_reservation_cannot_rewrite_winners() {
    let before = prepared_singleton();
    let (_, events) = evaluate_decision(before.clone(), &reserve("message_0", 4)).unwrap();
    let event = events.iter().next().unwrap();
    for mutation in 0..8 {
        let mut event = event.clone();
        if let Some(PeerEventCase::PeerTurnReserved(ref mut reserved)) = event.event {
            match mutation {
                0 => reserved.attempt = Some(2),
                1 => reserved.attempt = Some(0),
                2 => reserved.message_id = Some("foreign".into()),
                3 => reserved.batch_id = Some("foreign".into()),
                4 => {
                    reserved.attachment_ref = buffa::MessageField::some(proto::AttachmentRef {
                        peer_id: Some(identity("recipient").peer_id().as_str().to_owned()),
                        connector_id: Some("connector".into()),
                        generation: Some(2),
                    });
                }
                5 => {
                    reserved.reserved_at =
                        buffa::MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&time(2)));
                }
                6 => reserved.message_id = None,
                _ => reserved.attempt = None,
            }
        }
        assert!(trogon_peer::commands::state::evolve(before.clone(), &event).is_err());
    }
}

#[test]
fn replay_rejects_awaiting_human_and_existing_managed_reply() {
    let before = prepared_singleton();
    let (_, events) = evaluate_decision(before.clone(), &reserve("message_0", 4)).unwrap();
    let event = events.iter().next().unwrap();

    let mut waiting = before.clone();
    waiting.condition = Some(proto::PeerCondition::PEER_CONDITION_INPUT.into());
    assert_eq!(
        trogon_peer::commands::state::evolve(waiting, event),
        Err(EvolveError::InvalidMessageTransition)
    );

    let mut replied = before;
    replied = run(
        replied,
        &SendMessage::new(
            identity("recipient").owner().clone(),
            reference("recipient", 1),
            IdempotencyKey::new("managed-reply-message_0").unwrap(),
            MessageId::new("managed_reply").unwrap(),
            identity("sender").peer_id().clone(),
            CollaborationRef::new("collaboration").unwrap(),
            content(1, 3),
            Some(MessageId::new("message_0").unwrap()),
            time(4),
        ),
    );
    assert_eq!(
        trogon_peer::commands::state::evolve(replied, event),
        Err(EvolveError::InvalidMessageTransition)
    );
}

#[test]
fn pinned_turn_attempt_requires_exact_next_authorization() {
    let state = prepared_singleton();
    let reserved = run(state.clone(), &reserve("message_0", 4).for_attempt(1));
    assert_eq!(reserved.turn_attempts("message_0"), 1);
    assert_eq!(
        error(reserved.clone(), &reserve("message_0", 5).for_attempt(1)),
        MessageError::InvalidTransition
    );
    assert_eq!(
        error(state.clone(), &reserve("message_0", 4).for_attempt(2)),
        MessageError::InvalidTransition
    );
    assert_eq!(
        error(state.clone(), &reserve("message_0", 4).for_attempt(3)),
        MessageError::InvalidTransition
    );
    assert_eq!(
        error(state.clone(), &reserve("message_0", 4).for_attempt(0)),
        MessageError::InvalidTransition
    );
    assert_eq!(
        error(state.clone(), &reserve("message_0", 4).for_attempt(4)),
        MessageError::InvalidTransition
    );
    assert_eq!(
        error(
            state,
            &ReserveTurn::new(
                identity("recipient").owner().clone(),
                reference("recipient", 2),
                MessageId::new("message_0").unwrap(),
                time(4),
            )
            .for_attempt(1)
        ),
        MessageError::Guard(HeartbeatError::Fenced)
    );
    let authorized = run(reserved, &reserve("message_0", 5).for_attempt(2));
    assert_eq!(authorized.turn_attempts("message_0"), 2);
}

#[test]
fn reservation_requires_exact_unacknowledged_singleton_and_live_attachment() {
    assert_eq!(
        error(inbox(&[0], 1), &reserve("message_0", 3)),
        MessageError::InvalidTransition
    );
    let multi = run(inbox(&[0, 1], 1), &prepare(&[0, 1], 40, 3));
    assert_eq!(error(multi, &reserve("message_0", 4)), MessageError::InvalidTransition);
    let acknowledged = run(prepared_singleton(), &acknowledge("batch", 4));
    assert_eq!(
        error(acknowledged, &reserve("message_0", 5)),
        MessageError::InvalidTransition
    );
    assert_eq!(
        error(prepared_singleton(), &reserve("message_0", 2)),
        MessageError::InvalidTransition
    );
    assert_eq!(
        error(prepared_singleton(), &reserve("message_0", 10)),
        MessageError::Guard(HeartbeatError::Expired)
    );
    let foreign = ReserveTurn::new(
        TrustedPeerOwner::new(TenantId::new("tenant").unwrap(), CallerId::new("foreign").unwrap()),
        reference("recipient", 1),
        MessageId::new("message_0").unwrap(),
        time(4),
    );
    assert_eq!(
        error(prepared_singleton(), &foreign),
        MessageError::Guard(HeartbeatError::OwnerMismatch)
    );
}
