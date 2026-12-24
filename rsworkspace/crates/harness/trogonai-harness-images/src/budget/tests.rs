use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;

use super::*;

#[test]
fn a_budget_nothing_bounds_never_stops_the_work() {
    assert_eq!(CaptureBudget::unbounded().check(), Ok(()));
}

#[test]
fn a_cancelled_token_stops_the_work_before_the_clock_is_read() {
    let cancel = CancelToken::new();
    let budget = CaptureBudget::unbounded()
        .cancelled_by(cancel.clone())
        .ending_at(CaptureDeadline::new(
            Arc::new(FixedClock::new()),
            SystemTime::UNIX_EPOCH,
        ));

    cancel.cancel();

    assert_eq!(budget.check(), Err(CaptureAbandonedError::Cancelled));
}

#[test]
fn a_deadline_still_ahead_leaves_the_work_alone() {
    let budget = CaptureBudget::unbounded().ending_at(CaptureDeadline::new(
        Arc::new(FixedClock::new()),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1),
    ));

    assert_eq!(budget.check(), Ok(()));
}

#[test]
fn a_deadline_that_has_arrived_stops_the_work() {
    let clock = FixedClock::new();
    let budget = CaptureBudget::unbounded().ending_at(CaptureDeadline::new(
        Arc::new(clock.clone()),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1),
    ));

    assert_eq!(budget.check(), Ok(()));
    clock.advance(Duration::from_secs(1));

    assert_eq!(budget.check(), Err(CaptureAbandonedError::TimedOut));
}
