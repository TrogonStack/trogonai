use super::*;

use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;

#[test]
fn cancellation_state_preserves_caller_and_runtime_retirement_signals() {
    let cases = [
        (false, false, CancellationState::Active),
        (true, false, CancellationState::CallerCancelled),
        (false, true, CancellationState::RuntimeRetired),
        (true, true, CancellationState::CallerCancelledAndRuntimeRetired),
    ];
    for (caller, runtime, expected) in cases {
        let state = cancellation_state(caller, runtime);
        assert_eq!(state, expected);
        assert_eq!(state.cancelled(), expected != CancellationState::Active);
    }
}

#[test]
fn cancellation_sources_do_not_rewrite_either_owner() {
    let caller = AtomicBool::new(false);
    let runtime = AtomicBool::new(false);
    let sources = CancellationSources {
        caller: Some(&caller),
        runtime: Some(&runtime),
    };

    assert_eq!(sources.state(), CancellationState::Active);
    assert!(!sources.cancelled());
    runtime.store(true, Ordering::Release);
    assert_eq!(sources.state(), CancellationState::RuntimeRetired);
    assert!(!caller.load(Ordering::Acquire));
    caller.store(true, Ordering::Release);
    assert_eq!(sources.state(), CancellationState::CallerCancelledAndRuntimeRetired);
    assert!(runtime.load(Ordering::Acquire));
}

#[test]
fn a_missing_source_is_not_a_set_source() {
    let caller = AtomicBool::new(true);
    assert_eq!(CancellationSources::default().state(), CancellationState::Active);
    assert_eq!(
        CancellationSources {
            caller: Some(&caller),
            runtime: None,
        }
        .state(),
        CancellationState::CallerCancelled
    );
}

#[test]
fn an_operation_nobody_stopped_and_whose_clock_has_not_run_out_continues() {
    let control = OperationControl::until(1_000, None);
    assert_eq!(control.check(999), Ok(()));
}

#[test]
fn an_operation_reaching_its_deadline_is_out_of_time() {
    let control = OperationControl::until(1_000, None);
    assert_eq!(control.check(1_000), Err(OperationHaltedError::TimedOut));
    assert_eq!(control.check(1_001), Err(OperationHaltedError::TimedOut));
}

#[test]
fn who_gave_up_travels_with_the_refusal() {
    let caller = AtomicBool::new(true);
    let control = OperationControl::until(1_000, Some(&caller));
    assert_eq!(
        control.check(0),
        Err(OperationHaltedError::Cancelled(CancellationState::CallerCancelled))
    );
}

#[test]
fn a_retired_runtime_stops_an_operation_its_caller_still_wants() {
    let runtime = AtomicBool::new(true);
    let control = OperationControl {
        sources: CancellationSources {
            caller: None,
            runtime: Some(&runtime),
        },
        deadline_ms: 1_000,
    };
    assert_eq!(
        control.check(0),
        Err(OperationHaltedError::Cancelled(CancellationState::RuntimeRetired))
    );
}

#[test]
fn an_operation_somebody_gave_up_on_is_cancelled_rather_than_late() {
    let caller = AtomicBool::new(true);
    let control = OperationControl::until(1_000, Some(&caller));
    assert_eq!(
        control.check(9_000),
        Err(OperationHaltedError::Cancelled(CancellationState::CallerCancelled))
    );
}

#[test]
fn a_moved_deadline_is_the_deadline_the_operation_runs_against() {
    let gate = DeadlineGate::init(1_000);
    gate.pause_until(31_000);
    let control = OperationControl::until(gate.current_deadline_ms(), None);
    assert_eq!(control.check(20_000), Ok(()));
    assert_eq!(control.check(31_000), Err(OperationHaltedError::TimedOut));
}

#[test]
fn deadline_gate_pauses_input_and_resumes_with_one_fresh_operation_budget() {
    let gate = DeadlineGate::init(1_000);
    assert!(!gate.expired(999));
    assert!(gate.expired(1_000));

    gate.pause_until(31_000);
    assert!(!gate.expired(20_000));
    assert_eq!(gate.current_deadline_ms(), 31_000);
    assert!(gate.expired(31_000));

    gate.resume_at(20_000, 1_500);
    assert!(!gate.expired(21_499));
    assert!(gate.expired(21_500));
}

#[test]
fn deadline_gate_saturates_resumed_deadlines() {
    assert_eq!(resumed_deadline_ms(i64::MAX - 1, 2), i64::MAX);
    assert_eq!(resumed_deadline_ms(i64::MAX - 1, 1), i64::MAX);
    assert_eq!(resumed_deadline_ms(0, u32::MAX), i64::from(u32::MAX));
}

#[test]
fn awake_and_monotonic_millis_read_the_host_clock() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(1_250));
    assert_eq!(awake_millis(&clock), 1_250);
    assert_eq!(monotonic_millis(&clock), 1_250);
    assert_eq!(
        elicitation_deadline_ms(&clock),
        1_250 + i64::from(DEFAULT_ELICITATION_TIMEOUT_MS)
    );
}

#[test]
fn timestamp_millis_keeps_moments_either_side_of_the_epoch() {
    assert_eq!(timestamp_millis(SystemTime::UNIX_EPOCH), 0);
    assert_eq!(timestamp_millis(SystemTime::UNIX_EPOCH + Duration::from_millis(42)), 42);
    assert_eq!(timestamp_millis(SystemTime::UNIX_EPOCH - Duration::from_millis(7)), -7);
}
