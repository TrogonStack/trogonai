use super::{
    RecoveryFinishOutcome, RecoveryStartDecision, RecoveryState, RecoveryTrigger, decide_recovery_start,
    recovery_state_after_finish,
};

#[test]
fn the_first_automatic_trigger_schedules_and_the_first_explicit_one_runs_here() {
    assert_eq!(
        decide_recovery_start(RecoveryState::Pending, RecoveryTrigger::Automatic),
        RecoveryStartDecision::Schedule
    );
    assert_eq!(
        decide_recovery_start(RecoveryState::Pending, RecoveryTrigger::Explicit),
        RecoveryStartDecision::Start
    );
}

#[test]
fn a_pass_already_under_way_is_waited_on_by_a_caller_and_ignored_by_the_host() {
    for state in [RecoveryState::Scheduled, RecoveryState::Running] {
        assert_eq!(
            decide_recovery_start(state, RecoveryTrigger::Automatic),
            RecoveryStartDecision::NoEffect,
            "nothing is blocked on the automatic pass, so it never doubles one"
        );
        assert_eq!(
            decide_recovery_start(state, RecoveryTrigger::Explicit),
            RecoveryStartDecision::Wait,
            "the pass in flight is about to produce the answer this caller needs"
        );
    }
}

#[test]
fn a_deferred_pass_is_retried_only_by_a_caller_who_asked_for_one() {
    assert_eq!(
        decide_recovery_start(RecoveryState::Deferred, RecoveryTrigger::Automatic),
        RecoveryStartDecision::NoEffect,
        "one automatic pass per host, whatever it came to"
    );
    assert_eq!(
        decide_recovery_start(RecoveryState::Deferred, RecoveryTrigger::Explicit),
        RecoveryStartDecision::Start
    );
}

#[test]
fn a_completed_recovery_admits_nothing_further_from_either_trigger() {
    for trigger in [RecoveryTrigger::Automatic, RecoveryTrigger::Explicit] {
        assert_eq!(
            decide_recovery_start(RecoveryState::Complete, trigger),
            RecoveryStartDecision::NoEffect
        );
    }
}

#[test]
fn only_a_fully_reconciled_pass_completes_and_everything_else_defers() {
    assert_eq!(
        recovery_state_after_finish(RecoveryFinishOutcome::FullyReconciled),
        RecoveryState::Complete
    );
    assert_eq!(
        recovery_state_after_finish(RecoveryFinishOutcome::Incomplete),
        RecoveryState::Deferred
    );
    assert_eq!(
        recovery_state_after_finish(RecoveryFinishOutcome::Failed),
        RecoveryState::Deferred,
        "a pass that failed outright leaves the host retryable, not finished"
    );
}
