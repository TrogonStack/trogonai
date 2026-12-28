#![allow(clippy::unwrap_used)]
mod support;
use support::*;
use trogon_decider::{Decider, WritePrecondition, evaluate_decision};
use trogon_peer::*;
use trogonai_proto::peers::{PeerEventCase, v1alpha1 as proto};

fn exhausted_detached() -> PeerState {
    let mut state = run(inbox(&[0], 1), &prepare(&[0], 20, 3));
    for seconds in [4, 5, 6] {
        state = run(state, &reserve("message_0", seconds));
    }
    run(
        state,
        &Detach::new(
            identity("recipient").owner().clone(),
            reference("recipient", 1),
            time(7),
        ),
    )
}

fn retirement_event(seconds: i64) -> proto::PeerBatchRetired {
    proto::PeerBatchRetired {
        batch_id: Some("batch".into()),
        message_id: Some("message_0".into()),
        actor_id: Some("admin".into()),
        request_id: Some("retire-1".into()),
        reason: Some("automatic turns exhausted".into()),
        revision: Some(2),
        retired_at: buffa::MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&time(seconds))),
    }
}

fn retire(seconds: i64) -> RetireBatch {
    RetireBatch::new(identity("recipient").peer_id().clone(), retirement_event(seconds))
}

#[test]
fn retire_batch_releases_fifo_for_next_prepare_under_stream_unchanged() {
    assert_eq!(RetireBatch::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    let detached = exhausted_detached();
    let batch = detached
        .batches
        .iter()
        .find(|b| b.batch_id.as_deref() == Some("batch"))
        .unwrap();
    assert!(detached.batch_pending(batch));
    assert!(detached.retirement("message_0").is_none());

    let (retired, events) = evaluate_decision(detached.clone(), &retire(8)).unwrap();
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events.iter().next().unwrap().event,
        Some(PeerEventCase::PeerBatchRetired(ref event))
            if event.message_id.as_deref() == Some("message_0")
                && event.batch_id.as_deref() == Some("batch")
                && event.revision == Some(2)
                && !batch.acknowledged_at.is_set()
    ));
    assert!(!retired.batch_pending(batch));
    assert_eq!(
        retired.retirement("message_0").map(|event| event.request_id.as_deref()),
        Some(Some("retire-1"))
    );
    assert!(!batch.acknowledged_at.is_set());
    assert!(retired.batches.iter().all(|entry| !entry.acknowledged_at.is_set()));

    let next = run(
        retired,
        &Attach::new(
            identity("recipient"),
            ConnectorId::new("connector").unwrap(),
            CollaborationRef::new("collaboration").unwrap(),
            time(9),
        ),
    );
    let next = run(next, &intake(1, 1));
    let prepared = run(
        next,
        &PrepareBatch::new(
            identity("recipient").owner().clone(),
            reference("recipient", 2),
            BatchId::new("batch_next").unwrap(),
            TrustedBatchPlan::from_renderer(vec![MessageId::new("message_1").unwrap()], 20).unwrap(),
            time(10),
        ),
    );
    assert!(
        prepared
            .batches
            .iter()
            .any(|entry| entry.batch_id.as_deref() == Some("batch_next") && prepared.batch_pending(entry))
    );
}

#[test]
fn retire_batch_rejects_unready_and_corrupt_cases() {
    let detached = exhausted_detached();
    assert_eq!(
        error(run(inbox(&[0], 1), &prepare(&[0], 20, 3)), &retire(8)),
        MessageError::InvalidTransition
    );
    let mut short = run(inbox(&[0], 1), &prepare(&[0], 20, 3));
    short = run(short, &reserve("message_0", 4));
    short = run(short, &reserve("message_0", 5));
    short = run(
        short,
        &Detach::new(
            identity("recipient").owner().clone(),
            reference("recipient", 1),
            time(6),
        ),
    );
    assert_eq!(error(short, &retire(7)), MessageError::InvalidTransition);
    assert_eq!(error(detached.clone(), &retire(6)), MessageError::InvalidTransition);

    let mut bad = retirement_event(8);
    bad.revision = Some(1);
    assert_eq!(
        error(
            detached.clone(),
            &RetireBatch::new(identity("recipient").peer_id().clone(), bad)
        ),
        MessageError::InvalidTransition
    );

    let foreign = RetireBatch::new(identity("sender").peer_id().clone(), retirement_event(8));
    assert_eq!(error(detached.clone(), &foreign), MessageError::RecipientMismatch);

    let replied = {
        let mut state = exhausted_detached();
        state = run(
            state,
            &Attach::new(
                identity("recipient"),
                ConnectorId::new("connector").unwrap(),
                CollaborationRef::new("collaboration").unwrap(),
                time(8),
            ),
        );
        state = run(
            state,
            &SendMessage::new(
                identity("recipient").owner().clone(),
                reference("recipient", 2),
                IdempotencyKey::new("managed-reply-message_0").unwrap(),
                MessageId::new("managed_reply").unwrap(),
                identity("sender").peer_id().clone(),
                CollaborationRef::new("collaboration").unwrap(),
                content(1, 3),
                Some(MessageId::new("message_0").unwrap()),
                time(9),
            ),
        );
        run(
            state,
            &Detach::new(
                identity("recipient").owner().clone(),
                reference("recipient", 2),
                time(10),
            ),
        )
    };
    assert_eq!(error(replied, &retire(11)), MessageError::InvalidTransition);

    let retired = run(detached.clone(), &retire(8));
    assert_eq!(error(retired.clone(), &retire(9)), MessageError::AlreadyRetired);
    let reattached = run(
        retired,
        &Attach::new(
            identity("recipient"),
            ConnectorId::new("connector").unwrap(),
            CollaborationRef::new("collaboration").unwrap(),
            time(9),
        ),
    );
    let blocked_turn = ReserveTurn::new(
        identity("recipient").owner().clone(),
        reference("recipient", 2),
        MessageId::new("message_0").unwrap(),
        time(10),
    );
    assert_eq!(
        error(reattached.clone(), &blocked_turn),
        MessageError::InvalidTransition
    );
    let late_ack = AcknowledgeBatch::new(
        identity("recipient").owner().clone(),
        reference("recipient", 2),
        BatchId::new("batch").unwrap(),
        time(10),
    );
    assert_eq!(error(reattached, &late_ack), MessageError::AlreadyRetired);
}

#[test]
fn malformed_retirement_cannot_rewrite_winners() {
    let before = exhausted_detached();
    let (_, events) = evaluate_decision(before.clone(), &retire(8)).unwrap();
    let event = events.iter().next().unwrap();
    for mutation in 0..11 {
        let mut event = event.clone();
        if let Some(PeerEventCase::PeerBatchRetired(ref mut retired)) = event.event {
            match mutation {
                0 => retired.revision = Some(1),
                1 => retired.revision = None,
                2 => retired.message_id = Some("foreign".into()),
                3 => retired.batch_id = Some("foreign".into()),
                4 => retired.actor_id = Some(String::new()),
                5 => retired.request_id = None,
                6 => retired.reason = Some("\u{0007}".into()),
                7 => {
                    retired.retired_at =
                        buffa::MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&time(6)));
                }
                8 => retired.message_id = None,
                9 => retired.reason = Some("   ".into()),
                _ => retired.batch_id = None,
            }
        }
        assert!(trogon_peer::commands::state::evolve(before.clone(), &event).is_err());
    }
}

#[test]
fn retirement_capacity_release_allows_intake_after_quota_was_held() {
    let indices: Vec<_> = (0..64).collect();
    let mut state = run(inbox(&indices, 2048), &prepare(&[0], 2048, 3));
    for seconds in [4, 5, 6] {
        state = run(state, &reserve("message_0", seconds));
    }
    state = run(
        state,
        &Detach::new(
            identity("recipient").owner().clone(),
            reference("recipient", 1),
            time(7),
        ),
    );
    assert_eq!(error(state.clone(), &intake(64, 1)), MessageError::DeferIntake);
    state = run(state, &retire(8));
    let open = run(
        state,
        &Attach::new(
            identity("recipient"),
            ConnectorId::new("connector").unwrap(),
            CollaborationRef::new("collaboration").unwrap(),
            time(9),
        ),
    );
    let accepted = run(open, &intake(64, 1));
    assert!(
        accepted
            .inbox
            .iter()
            .any(|entry| entry.message.message_id.as_deref() == Some("message_64"))
    );
}

#[test]
fn retirement_fences_replies_on_both_decision_and_replay() {
    let detached = exhausted_detached();
    let attach = Attach::new(
        identity("recipient"),
        ConnectorId::new("connector").unwrap(),
        CollaborationRef::new("collaboration").unwrap(),
        time(9),
    );
    let live = run(detached.clone(), &attach);
    let retired = run(run(detached, &retire(8)), &attach);
    for (key, parent) in [("late", Some("message_0")), ("managed-reply-message_0", None)] {
        let reply = SendMessage::new(
            identity("recipient").owner().clone(),
            reference("recipient", 2),
            IdempotencyKey::new(key).unwrap(),
            MessageId::new("late_reply").unwrap(),
            identity("sender").peer_id().clone(),
            CollaborationRef::new("collaboration").unwrap(),
            content(1, 3),
            parent.map(|id| MessageId::new(id).unwrap()),
            time(10),
        );
        assert_eq!(error(retired.clone(), &reply), MessageError::AlreadyRetired);
        let (_, events) = evaluate_decision(live.clone(), &reply).unwrap();
        let accepted = events.iter().next().unwrap();
        assert!(trogon_peer::commands::state::evolve(retired.clone(), accepted).is_err());
    }
}
