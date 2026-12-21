//! Unit tests for the `ask::run::headless_interrupt` module.

use super::*;
use std::time::Duration;

#[test]
fn a_caught_signal_cancels_the_token_the_run_is_parked_on() {
    let _serialized = lock_process_signal_state();
    let scope = Scope::install(true).expect("the scope installs");
    let cancel = CancelToken::new();
    let forwarder = scope.forward_to(cancel.clone()).expect("an installed scope forwards");
    forwarder
        .observed_idle
        .recv_timeout(Duration::from_secs(5))
        .expect("the forwarder polls while no signal is pending");
    assert!(!cancel.is_cancelled(), "idle polling must leave the run active");

    SIGTERM_FLAG.store(true, Ordering::SeqCst);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !cancel.is_cancelled() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(cancel.is_cancelled());
    assert_eq!(scope.exit_code(), EXIT_CODE_TERMINATION);
}

#[test]
fn a_run_without_signal_handling_forwards_nothing() {
    let scope = Scope::install(false).expect("inert scope always installs");
    assert!(scope.forward_to(CancelToken::new()).is_none());
}

#[test]
fn disabled_scope_never_reports_requested() {
    let scope = Scope::install(false).expect("inert scope always installs");
    assert!(!scope.requested());
    assert_eq!(scope.exit_code(), EXIT_CODE_INTERRUPT);
}

#[test]
fn coordinator_allows_one_scope_at_a_time() {
    let _serialized = lock_process_signal_state();
    let first = Scope::install(true).expect("first scope installs");
    assert!(!cancel_requested(), "install resets the shared flags");
    let second = Scope::install(true);
    assert!(matches!(
        second,
        Err(HeadlessInterruptInstallError::HeadlessInterruptBusy)
    ));

    SIGINT_FLAG.store(true, Ordering::SeqCst);
    assert!(cancel_requested());
    assert!(first.requested(), "an installed scope shares the same flag");
    SIGINT_FLAG.store(false, Ordering::SeqCst);

    drop(first);
    let third = Scope::install(true).expect("coordinator is free again");
    drop(third);
}
