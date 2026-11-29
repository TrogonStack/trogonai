use super::DeliveryLimit;

#[test]
fn jetstreams_no_limit_values_never_reach_a_last_delivery() {
    for max_deliver in [-1, 0] {
        let limit = DeliveryLimit::from_max_deliver(max_deliver);
        assert_eq!(limit, DeliveryLimit::Unlimited);
        assert!(!limit.is_last(i64::MAX));
    }
}

#[test]
fn the_delivery_that_reaches_the_limit_is_the_last() {
    let limit = DeliveryLimit::from_max_deliver(5);
    assert!(!limit.is_last(4));
    assert!(limit.is_last(5));
}
