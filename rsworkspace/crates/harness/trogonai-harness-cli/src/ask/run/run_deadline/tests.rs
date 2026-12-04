//! Unit tests for the `ask::run::run_deadline` module.

use super::*;

#[test]
fn a_passed_deadline_cancels_the_run_and_says_it_expired() {
    let cancel = CancelToken::new();
    let mut deadline = RunDeadline::arm(Duration::from_millis(20), cancel.clone());
    assert!(deadline.armed());
    let started = Instant::now();
    while !cancel.is_cancelled() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the deadline never cancelled the run"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(deadline.disarm());
}

#[test]
fn a_deadline_disarmed_in_time_neither_cancels_nor_expires() {
    let cancel = CancelToken::new();
    let mut deadline = RunDeadline::arm(Duration::from_secs(60), cancel.clone());
    assert!(!deadline.disarm());
    assert!(!cancel.is_cancelled());
}
