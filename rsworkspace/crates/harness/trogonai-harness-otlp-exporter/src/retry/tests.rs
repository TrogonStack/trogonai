use super::*;

#[test]
fn only_the_statuses_the_specification_names_are_retried() {
    for status in [429, 502, 503, 504] {
        assert_eq!(classify(status), Answer::Retryable, "{status}");
    }
    for status in [400, 401, 403, 404, 413, 500, 501] {
        assert_eq!(classify(status), Answer::Final, "{status}");
    }
    assert_eq!(classify(200), Answer::Accepted);
}

#[test]
fn retry_after_is_read_as_seconds_and_a_date_is_left_to_backoff() {
    assert_eq!(retry_after(" 3 "), Some(Duration::from_secs(3)));
    assert_eq!(retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
    assert_eq!(retry_after("-1"), None);
}

#[test]
fn backoff_doubles_up_to_its_cap_and_never_waits_less_than_half() {
    assert_eq!(backoff(0, 0), Duration::from_millis(250));
    assert_eq!(backoff(1, 0), Duration::from_millis(500));
    assert_eq!(backoff(10, 0), Duration::from_secs(4));
    assert!(backoff(10, u64::MAX) < Duration::from_secs(8));
}
