use std::time::Duration;

use super::redelivery_delay;

#[test]
fn the_redelivery_wait_doubles_up_to_a_cap() {
    assert_eq!(redelivery_delay(1), Duration::from_secs(5));
    assert_eq!(redelivery_delay(2), Duration::from_secs(10));
    assert_eq!(redelivery_delay(3), Duration::from_secs(20));
    assert_eq!(redelivery_delay(7), Duration::from_secs(300));
    assert_eq!(redelivery_delay(i64::MAX), Duration::from_secs(300));
}
