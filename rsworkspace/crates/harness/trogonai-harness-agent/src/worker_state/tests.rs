use super::*;

fn request(id: u64) -> PermissionRequest {
    PermissionRequest::new(id, "write to a file").expect("a label a prompt can carry")
}

#[test]
fn a_loop_nobody_has_asked_for_anything_is_idle() {
    let snapshot = StateSnapshot::default();

    assert!(!snapshot.processing);
    assert_eq!(snapshot.active_turn_id, None);
    assert_eq!(snapshot.queued_count, 0);
    assert_eq!(snapshot.pending_event_count, 0);
    assert_eq!(snapshot.queue_review_reason, None);
    assert!(!snapshot.cancel_requested);
    assert!(snapshot.pending_permission.is_none());
}

#[test]
fn a_permission_question_answers_to_the_number_it_was_asked_under() {
    let pending = PendingPermissionReview::new(request(7));

    assert_eq!(pending.request_id(), 7);
    assert!(pending.review.is_none());
}

#[test]
fn a_question_about_a_file_carries_the_change_it_is_about() {
    let review = FileReview::new(b"one\n", b"two\n").expect("a review of four bytes");
    let pending = PendingPermissionReview::new(request(7)).about(&review);

    assert_eq!(pending.request_id(), 7);
    assert_eq!(pending.review, Some(&review));
}

#[test]
fn a_batch_nobody_attributed_came_from_the_model() {
    let batch = PendingQuestionBatchSnapshot::new(Vec::new());

    assert_eq!(batch.source, QuestionPromptSource::AgentQuestion);
    assert!(batch.entries.is_empty());
}

#[test]
fn a_batch_can_say_it_came_from_somewhere_else() {
    let batch = PendingQuestionBatchSnapshot::new(vec![QuestionBatchEntry::new("which route?", Vec::new())])
        .asked_by(QuestionPromptSource::RouteRecovery);

    assert_eq!(batch.source, QuestionPromptSource::RouteRecovery);
    assert_eq!(batch.entries.len(), 1);
}

#[test]
fn a_turn_that_could_not_be_finished_off_closes_admission() {
    let snapshot = InteractiveAdmissionSnapshot::FinalizationFailed(FinalizationFailure {
        turn_id: TurnId::new(3),
        outcome: TurnPresentationOutcome::Failed,
    });

    assert_ne!(snapshot, InteractiveAdmissionSnapshot::Open);
    assert_ne!(snapshot, InteractiveAdmissionSnapshot::Stopped);
}
