use super::*;

#[test]
fn cancelling_a_persistent_child_leaves_it_alive_and_a_one_off_child_finished() {
    for current in [
        State::Queued,
        State::Running,
        State::AwaitingApproval,
        State::Interrupted,
    ] {
        assert_eq!(
            next_lifecycle_state(Mode::Persistent, current, LifecycleAction::Cancel, false, None),
            Ok(State::Idle)
        );
        assert_eq!(
            next_lifecycle_state(Mode::OneOff, current, LifecycleAction::Cancel, false, None),
            Ok(State::Cancelled)
        );
    }
}

#[test]
fn a_child_that_is_not_working_cannot_be_cancelled() {
    for current in [
        State::Idle,
        State::Completed,
        State::Failed,
        State::Cancelled,
        State::Archived,
    ] {
        assert_eq!(
            next_lifecycle_state(Mode::OneOff, current, LifecycleAction::Cancel, false, None),
            Err(TransitionError {
                current,
                action: LifecycleAction::Cancel
            })
        );
    }
}

#[test]
fn resuming_goes_to_work_only_when_there_is_work_waiting() {
    assert_eq!(
        next_lifecycle_state(Mode::OneOff, State::Interrupted, LifecycleAction::Resume, true, None),
        Ok(State::Queued)
    );
    assert_eq!(
        next_lifecycle_state(Mode::OneOff, State::Interrupted, LifecycleAction::Resume, false, None),
        Ok(State::Idle)
    );
    assert_eq!(
        next_lifecycle_state(Mode::OneOff, State::Queued, LifecycleAction::Resume, true, None),
        Ok(State::Queued)
    );
    assert!(next_lifecycle_state(Mode::OneOff, State::Queued, LifecycleAction::Resume, false, None).is_err());
    assert!(next_lifecycle_state(Mode::OneOff, State::Idle, LifecycleAction::Resume, true, None).is_err());
}

#[test]
fn closing_archives_anything_that_is_not_already_archived() {
    assert_eq!(
        next_lifecycle_state(Mode::OneOff, State::Running, LifecycleAction::Close, false, None),
        Ok(State::Archived)
    );
    assert!(next_lifecycle_state(Mode::OneOff, State::Archived, LifecycleAction::Close, false, None).is_err());
}

#[test]
fn reopening_puts_a_child_back_where_it_was_unless_work_is_waiting_for_it() {
    assert!(next_lifecycle_state(Mode::OneOff, State::Idle, LifecycleAction::Reopen, false, None).is_err());
    assert_eq!(
        next_lifecycle_state(
            Mode::OneOff,
            State::Archived,
            LifecycleAction::Reopen,
            true,
            Some(State::Completed)
        ),
        Ok(State::Queued)
    );
    for terminal in [State::Completed, State::Failed, State::Cancelled] {
        assert_eq!(
            next_lifecycle_state(
                Mode::OneOff,
                State::Archived,
                LifecycleAction::Reopen,
                false,
                Some(terminal)
            ),
            Ok(terminal)
        );
    }
    for other in [None, Some(State::Running), Some(State::Idle)] {
        assert_eq!(
            next_lifecycle_state(Mode::OneOff, State::Archived, LifecycleAction::Reopen, false, other),
            Ok(State::Idle)
        );
    }
}

#[test]
fn a_restart_interrupts_live_work_and_leaves_everything_else_alone() {
    for live in [State::Queued, State::Running, State::AwaitingApproval] {
        assert_eq!(state_after_restart(live), State::Interrupted);
    }
    for settled in [
        State::Idle,
        State::Interrupted,
        State::Completed,
        State::Failed,
        State::Cancelled,
        State::Archived,
    ] {
        assert_eq!(state_after_restart(settled), settled);
        assert!(settled.is_settled());
    }
}

#[test]
fn a_refused_transition_says_what_was_asked_of_what() {
    let refused = next_lifecycle_state(Mode::OneOff, State::Completed, LifecycleAction::Cancel, false, None)
        .expect_err("a finished child cannot be cancelled");
    assert_eq!(
        refused.to_string(),
        "a child that is completed cannot be asked to cancel"
    );
}
