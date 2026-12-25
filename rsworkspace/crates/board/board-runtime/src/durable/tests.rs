use std::time::Duration;

use super::retry_delay;
use crate::constants::DURABLE_RETRY_CEILING;

#[test]
fn a_retry_backs_off_to_a_ceiling() {
    assert_eq!(retry_delay(0), Duration::from_secs(1));
    assert_eq!(retry_delay(1), Duration::from_secs(1));
    assert_eq!(retry_delay(3), Duration::from_secs(4));
    assert_eq!(retry_delay(i64::MAX), DURABLE_RETRY_CEILING);
}
