#![allow(clippy::unwrap_used)]
mod support;
use support::*;
use trogon_decider::WritePrecondition;
use trogon_peer::*;
use trogonai_proto::peers::v1alpha1 as proto;

#[test]
fn cancelled_disposal_works_before_expiry_and_is_idempotent() {
    assert_eq!(DisposeMessage::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    let command = DisposeMessage::new(evidence(0, 1), TerminalDisposition::Cancelled, time(3));
    assert_eq!(command.disposition(), TerminalDisposition::Cancelled);
    let disposed = run(enrolled("recipient", 0), &command);
    assert_eq!(
        disposed.dispositions[0].outcome.and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED)
    );
    assert!(disposed.dispositions[0].batch_id.is_none());
    assert!(matches!(
        error(disposed, &command),
        MessageError::AlreadyDisposed(_)
    ));
}

#[test]
fn cancelled_intaken_message_does_not_block_later_preparation() {
    let state = run(
        inbox(&[0, 1], 1),
        &DisposeMessage::new(evidence(0, 1), TerminalDisposition::Cancelled, time(3)),
    );
    let prepared = run(state, &prepare(&[1], 20, 3));
    assert_eq!(prepared.batches[0].message_ids, vec!["message_1".to_owned()]);
    assert_eq!(
        prepared.dispositions[0].outcome.and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED)
    );
    assert_eq!(
        prepared.dispositions[1].outcome.and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED)
    );
}

#[test]
fn cancelled_disposition_can_settle_sender_outbox() {
    let recipient = run(
        enrolled("recipient", 0),
        &DisposeMessage::new(evidence(0, 1), TerminalDisposition::Cancelled, time(3)),
    );
    let sender = run(run(enrolled("sender", 0), &send(0, 1, 1)), &settle(&recipient, 0));
    assert_eq!(
        sender.outbox[0].settlement.outcome.and_then(|v| v.as_known()),
        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED)
    );
    assert!(matches!(
        error(sender, &settle(&recipient, 0)),
        MessageError::AlreadySettled(_)
    ));
}

#[test]
fn prepared_winner_rejects_competing_cancellation() {
    let prepared = run(inbox(&[0], 1), &prepare(&[0], 20, 3));
    assert!(matches!(
        error(
            prepared,
            &DisposeMessage::new(evidence(0, 1), TerminalDisposition::Cancelled, time(4))
        ),
        MessageError::AlreadyDisposed(_)
    ));
}
