use super::*;

#[test]
fn a_run_nothing_watches_is_never_interrupted() {
    let control = DevboxControl::uninterruptible();

    assert!(!control.can_interrupt());
    assert_eq!(control.interruption(i64::MAX), None);
    assert_eq!(control.check(0), Ok(()));
}

#[test]
fn a_raised_flag_stops_the_run_before_the_clock_is_consulted() {
    let flag = CancelToken::new();
    let control = DevboxControl::uninterruptible()
        .with_cancellation(flag.clone())
        .with_deadline(RunDeadline::new(0, 10));

    assert!(control.can_interrupt());
    assert_eq!(control.interruption(0), None);

    flag.cancel();
    assert_eq!(control.interruption(1_000), Some(DevboxError::Cancelled));
}

#[test]
fn a_window_that_has_run_out_stops_the_run() {
    let control = DevboxControl::uninterruptible().with_deadline(RunDeadline::new(100, 50));

    assert!(control.can_interrupt());
    assert_eq!(control.check(149), Ok(()));
    assert_eq!(control.check(150), Err(DevboxError::TimedOut));
}

#[test]
fn a_remote_interruption_is_the_same_ending_as_a_local_one() {
    assert_eq!(DevboxError::Cancelled.cause(), Some(TerminationCause::Cancelled));
    assert_eq!(DevboxError::TimedOut.cause(), Some(TerminationCause::TimedOut));
}
