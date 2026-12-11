use std::time::Duration;

use super::*;

#[test]
fn v1_budget_is_580_seconds() {
    let policy = RedeliveryPolicy::v1().unwrap();
    assert_eq!(policy.budget().as_duration(), Duration::from_secs(580));
}

#[test]
fn nak_delay_follows_the_backoff_and_repeats_the_last_one() {
    let policy = RedeliveryPolicy::v1().unwrap();
    assert_eq!(policy.nak_delay(1, None), Duration::from_secs(10));
    assert_eq!(policy.nak_delay(2, None), Duration::from_secs(30));
    assert_eq!(policy.nak_delay(4, None), Duration::from_secs(120));
    assert_eq!(policy.nak_delay(9, None), Duration::from_secs(120));
}

#[test]
fn a_hint_shortens_but_never_lengthens_the_delay() {
    let policy = RedeliveryPolicy::v1().unwrap();
    assert_eq!(
        policy.nak_delay(1, Some(Duration::from_secs(3))),
        Duration::from_secs(3)
    );
    assert_eq!(
        policy.nak_delay(1, Some(Duration::from_secs(900))),
        Duration::from_secs(10)
    );
}

#[test]
fn the_fifth_delivery_is_the_last() {
    let policy = RedeliveryPolicy::v1().unwrap();
    assert!(!policy.is_last_delivery(4));
    assert!(policy.is_last_delivery(5));
}

#[test]
fn rejects_an_empty_or_zero_backoff() {
    assert_eq!(
        RedeliveryPolicy::new(Vec::new(), 5, ACK_WAIT, BUDGET_MARGIN),
        Err(RedeliveryPolicyError::NoBackoff)
    );
    assert_eq!(
        RedeliveryPolicy::new(vec![Duration::ZERO], 5, ACK_WAIT, BUDGET_MARGIN),
        Err(RedeliveryPolicyError::ZeroBackoff)
    );
    assert_eq!(
        RedeliveryPolicy::new(vec![Duration::from_secs(1)], 0, ACK_WAIT, BUDGET_MARGIN),
        Err(RedeliveryPolicyError::ZeroMaxDeliver)
    );
}
