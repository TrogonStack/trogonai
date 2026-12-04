use super::*;
use crate::paint_plan::MAX_FRAME_INVALIDATION_RANGES;

fn invalidation(reason: FrameInvalidationReason, top: u16, bottom: u16) -> FrameInvalidationRange {
    FrameInvalidationRange { reason, top, bottom }
}

#[test]
fn reasons_coalesce_and_invalidations_remain_bounded() {
    let mut state = RenderRequestState::default();
    state.request(Reason::Footer);
    state.request(Reason::Footer);
    state.request(Reason::Transcript);
    assert_eq!(state.pending_reason_count(), 2);
    assert!(state.has_reason(Reason::Footer));
    assert!(state.has_reason(Reason::Transcript));

    for row in 1..=MAX_FRAME_INVALIDATION_RANGES as u16 + 1 {
        state.request_invalidation(invalidation(FrameInvalidationReason::ExternalClear, row, row));
    }

    assert!(state.has_reason(Reason::ExternalDamage));
    assert_eq!(state.pending_invalidations().len, 1);
    assert_eq!(state.pending_invalidations().ranges()[0].top, 1);
    assert_eq!(
        state.pending_invalidations().ranges()[0].bottom,
        MAX_FRAME_INVALIDATION_RANGES as u16 + 1
    );
}

#[test]
fn committing_acknowledges_only_captured_work() {
    let mut state = RenderRequestState::default();
    state.request(Reason::Footer);

    let mut attempt = state.begin_attempt().unwrap().unwrap();
    assert!(attempt.snapshot.reasons.contains(Reason::Footer));
    assert!(!attempt.state_mut().has_pending());
    assert_eq!(
        attempt.state_mut().begin_attempt().unwrap_err(),
        BeginAttemptError::AttemptInProgress
    );
    attempt.state_mut().request(Reason::Transcript);
    attempt.commit(1_000, 50, false);

    assert!(!state.has_reason(Reason::Footer));
    assert!(state.has_reason(Reason::Transcript));
}

#[test]
fn retry_restores_captured_work_with_requests_raised_during_attempt() {
    let mut state = RenderRequestState::default();
    state.request(Reason::Footer);
    state.request_invalidation(invalidation(FrameInvalidationReason::PartialWrite, 2, 3));

    let mut attempt = state.begin_attempt().unwrap().unwrap();
    attempt.state_mut().request(Reason::Modal);
    attempt.restore();

    assert!(state.has_reason(Reason::Footer));
    assert!(state.has_reason(Reason::Modal));
    assert!(state.has_reason(Reason::ExternalDamage));
    assert_eq!(state.pending_invalidations().len, 1);
    assert_eq!(
        state.pending_invalidations().ranges()[0].reason,
        FrameInvalidationReason::PartialWrite
    );
}

#[test]
fn input_pending_aborts_have_a_deterministic_starvation_bound() {
    let mut state = RenderRequestState::default();
    for _ in 0..MAX_CONSECUTIVE_INPUT_PENDING_ABORTS {
        assert!(state.permits_input_pending_abort());
        state.note_input_pending_abort();
    }
    assert!(!state.permits_input_pending_abort());
    state.reset_input_pending_abort_streak();
    assert!(state.permits_input_pending_abort());
}

#[test]
fn dropping_an_unfinished_attempt_restores_captured_work() {
    let mut state = RenderRequestState::default();
    state.request(Reason::Footer);
    state.request_invalidation(invalidation(FrameInvalidationReason::ExternalClear, 2, 4));
    {
        let mut attempt = state.begin_attempt().unwrap().unwrap();
        attempt.state_mut().request(Reason::Modal);
    }

    assert!(state.has_reason(Reason::Footer));
    assert!(state.has_reason(Reason::Modal));
    assert!(state.has_reason(Reason::ExternalDamage));
    assert_eq!(state.pending_invalidations().len, 1);
}

#[test]
fn resize_signals_extend_deadline_and_block_attempts_until_cleared() {
    let mut state = RenderRequestState::default();
    state.observe_resize_signal(100, 80);
    assert!(state.blocks_frame_commit());
    assert!(!state.should_apply_deferred_resize(179));
    assert!(state.should_apply_deferred_resize(180));

    state.observe_resize_signal(170, 80);
    assert!(!state.should_apply_deferred_resize(249));
    assert!(state.should_apply_deferred_resize(250));
    assert!(state.begin_attempt().unwrap().is_none());

    state.complete_resize_geometry(false);
    assert!(!state.blocks_frame_commit());
    assert!(state.has_reason(Reason::Resize));
}

#[test]
fn resize_signal_does_not_create_settled_replay_provenance() {
    let mut state = RenderRequestState::default();
    state.observe_resize_signal(100, 80);
    assert!(state.resize_dirty);
    assert!(!state.pending_settled_width_reflow);
}

#[test]
fn resize_lifecycle_stays_pending_until_settled_reset_commits() {
    let mut state = RenderRequestState::default();
    state.observe_resize_signal(100, 80);
    assert!(state.resize_lifecycle_pending());
    assert!(state.blocks_frame_commit());

    state.complete_resize_geometry(true);
    assert!(state.resize_lifecycle_pending());
    assert!(!state.blocks_frame_commit());
    state.observe_resize_signal(170, 80);
    state.complete_resize_geometry(false);
    assert!(state.resize_lifecycle_pending());
    assert!(!state.blocks_frame_commit());

    state.acknowledge_settled_resize_commit();
    assert!(!state.resize_lifecycle_pending());
}

#[test]
fn frame_admission_block_defers_attempts_without_dropping_work() {
    let mut state = RenderRequestState::default();
    state.request(Reason::Footer);
    state.begin_frame_admission_block();
    assert!(state.begin_attempt().unwrap().is_none());
    state.request(Reason::Transcript);
    state.end_frame_admission_block();

    let attempt = state.begin_attempt().unwrap().unwrap();
    assert!(attempt.snapshot.reasons.contains(Reason::Footer));
    assert!(attempt.snapshot.reasons.contains(Reason::Transcript));
    attempt.restore();
}

#[test]
fn submitted_prompt_transition_coalesces_until_presentation() {
    let mut state = RenderRequestState::default();
    state.request(Reason::Transcript);
    state.begin_submitted_prompt_transition();
    state.begin_submitted_prompt_transition();
    assert!(state.submitted_prompt_transition_pending());
    assert!(state.begin_attempt().unwrap().is_none());

    state.begin_frame_admission_block();
    state.request(Reason::Footer);
    state.finish_submitted_prompt_transition();
    state.finish_submitted_prompt_transition();
    assert!(!state.submitted_prompt_transition_pending());
    assert!(state.blocks_frame_commit());
    state.end_frame_admission_block();

    let attempt = state.begin_attempt().unwrap().unwrap();
    assert!(attempt.snapshot.reasons.contains(Reason::Transcript));
    assert!(attempt.snapshot.reasons.contains(Reason::Footer));
    attempt.restore();
}

#[test]
fn approval_settlement_ignores_animation_and_notification_work() {
    let mut state = RenderRequestState::default();
    assert!(state.settled_for_approval());
    state.request(Reason::Animation);
    assert!(state.settled_for_approval());
    state.clear_reason(Reason::Animation);
    state.request(Reason::Notification);
    assert!(state.settled_for_approval());
    state.clear_reason(Reason::Notification);

    state.request(Reason::Modal);
    let attempt = state.begin_attempt().unwrap().unwrap();
    assert!(!attempt.state.settled_for_approval());
    attempt.commit(1_000, 50, false);
    assert!(state.settled_for_approval());

    state.request_invalidation(invalidation(FrameInvalidationReason::ExternalClear, 2, 4));
    let invalidated = state.begin_attempt().unwrap().unwrap();
    assert!(!invalidated.state.settled_for_approval());
    invalidated.restore();
    assert!(!state.settled_for_approval());
    state.begin_attempt().unwrap().unwrap().commit(1_100, 50, false);
    assert!(state.settled_for_approval());

    state.observe_resize_signal(1_200, 80);
    assert!(!state.settled_for_approval());
}

#[test]
fn approval_settlement_ignores_footer_transcript_and_subagent_panel_work() {
    let mut state = RenderRequestState::default();
    for reason in [Reason::Footer, Reason::Transcript, Reason::SubagentPanel] {
        state.request(reason);
        assert!(state.settled_for_approval());
        state.clear_reason(reason);
    }
    for reason in [
        Reason::Modal,
        Reason::Resize,
        Reason::ExternalDamage,
        Reason::FirstFrame,
    ] {
        state.request(reason);
        assert!(!state.settled_for_approval());
        state.clear_reason(reason);
    }

    state.request(Reason::Footer);
    state.request(Reason::Modal);
    assert!(!state.settled_for_approval());
}

#[test]
fn animation_phase_and_deadline_publish_only_after_commit() {
    let mut state = RenderRequestState {
        animation_visible: true,
        animation_next_deadline_ms: 1_000,
        ..RenderRequestState::default()
    };
    assert!(!state.request_animation_due(999));
    assert!(state.request_animation_due(1_000));
    assert_eq!(state.visible_animation_phase(), -8);
    assert!(!state.request_animation_due(1_001));

    let mut attempt = state.begin_attempt().unwrap().unwrap();
    let candidate = attempt.snapshot.animation_candidate.unwrap();
    assert_eq!(candidate.phase, -7);
    assert!(!attempt.state_mut().request_animation_due(1_050));
    attempt.commit(1_200, 50, true);

    assert_eq!(state.visible_animation_phase(), candidate.phase);
    assert_eq!(state.animation_next_deadline_ms, 1_250);
}

#[test]
fn compaction_revisions_request_footer_repaint_without_restarting_animation() {
    let mut state = RenderRequestState::default();
    state.observe_compaction_revision(1);
    assert!(state.has_reason(Reason::Footer));
    state.clear_reason(Reason::Footer);
    state.observe_compaction_revision(1);
    assert!(!state.has_pending());
    state.animation_next_deadline_ms = 100;
    state.observe_compaction_revision(2);
    assert!(state.has_reason(Reason::Footer));
    assert_eq!(state.animation_next_deadline_ms, 100);
}

#[test]
fn animation_retry_preserves_candidate_and_later_requests() {
    let mut state = RenderRequestState {
        animation_visible: true,
        animation_next_deadline_ms: 1_000,
        ..RenderRequestState::default()
    };
    assert!(state.request_animation_due(1_000));

    let mut first = state.begin_attempt().unwrap().unwrap();
    let first_candidate = first.snapshot.animation_candidate.unwrap();
    first.state_mut().request(Reason::Footer);
    first.restore();

    let retry = state.begin_attempt().unwrap().unwrap();
    assert_eq!(retry.snapshot.animation_candidate, Some(first_candidate));
    assert!(retry.snapshot.reasons.contains(Reason::Animation));
    assert!(retry.snapshot.reasons.contains(Reason::Footer));
    retry.restore();
}
