use super::*;

#[test]
fn failures_back_off_to_a_bound_and_a_success_resets_the_interval() {
    let mut backoff = LiveReadBackoff::new();
    assert_eq!(backoff.delay(), LIVE_READ_INTERVAL);
    backoff.failed("transport");
    assert_eq!(backoff.delay(), LIVE_READ_INTERVAL * 2);
    backoff.failed("transport");
    assert_eq!(backoff.delay(), LIVE_READ_INTERVAL * 4);
    for _ in 0..64 {
        backoff.failed("transport");
    }
    assert_eq!(backoff.delay(), LIVE_READ_MAX_BACKOFF);
    backoff.succeeded();
    assert_eq!(backoff.delay(), LIVE_READ_INTERVAL);
}

#[test]
fn only_a_change_of_failure_kind_or_a_recovery_is_worth_logging() {
    let mut backoff = LiveReadBackoff::new();
    assert!(!backoff.succeeded(), "a success without a failure before it is routine");
    assert!(backoff.failed("transport"));
    assert!(!backoff.failed("transport"));
    assert!(!backoff.failed("transport"));
    assert!(backoff.failed("configuration"));
    assert!(backoff.succeeded());
    assert!(!backoff.succeeded());
    assert!(
        backoff.failed("configuration"),
        "a failure after a recovery is news again"
    );
}
