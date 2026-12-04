use trogonai_harness_host::memory::FixedClock;

use super::*;

#[test]
fn a_request_deadline_is_whichever_of_its_own_and_its_operation_runs_out_first() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(10));
    let operation = Deadline::at(Duration::from_secs(12));

    assert_eq!(
        Deadline::for_request(&clock, Duration::from_secs(5), None),
        Deadline::at(Duration::from_secs(15))
    );
    assert_eq!(
        Deadline::for_request(&clock, Duration::from_secs(5), Some(operation)),
        operation
    );
    assert_eq!(
        Deadline::for_request(&clock, Duration::from_secs(1), Some(operation)),
        Deadline::at(Duration::from_secs(11))
    );
}

#[test]
fn a_deadline_is_up_the_moment_the_clock_reaches_it() {
    let clock = FixedClock::new();
    let deadline = Deadline::after(&clock, Duration::from_millis(100));

    assert!(!deadline.expired(&clock));
    assert_eq!(deadline.remaining(&clock), Duration::from_millis(100));

    clock.advance(Duration::from_millis(100));
    assert!(deadline.expired(&clock));
    assert_eq!(deadline.remaining(&clock), Duration::ZERO);

    clock.advance(Duration::from_millis(100));
    assert!(deadline.expired(&clock));
    assert_eq!(deadline.remaining(&clock), Duration::ZERO);
}

#[test]
fn a_negative_operation_deadline_is_already_up() {
    assert_eq!(Deadline::at_millis(-5), Deadline::at(Duration::ZERO));
}
