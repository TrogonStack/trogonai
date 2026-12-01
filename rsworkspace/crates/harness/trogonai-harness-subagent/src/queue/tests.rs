use super::*;

#[test]
fn a_queued_turn_starts_pending_with_no_evidence_behind_it() {
    let message = QueuedMessage::new(
        OperationId::new("m1").expect("an id is text"),
        SessionId::new("child-1").expect("an id is a name"),
        "review this",
        UnixMillis::new(1),
    );
    assert_eq!(message.status, QueueStatus::Pending);
    assert_eq!(message.root_user_evidence, None);
    assert_eq!(message.root_user_intent_context, None);
    assert_eq!(message.cancellation_reason, None);
}

#[test]
fn every_status_is_written_under_one_spelling() {
    assert_eq!(QueueStatus::default(), QueueStatus::Pending);
    assert_eq!(QueueStatus::AwaitingApproval.label(), "awaiting_approval");
    assert_eq!(QueueStatus::Interrupted.label(), "interrupted");
}
