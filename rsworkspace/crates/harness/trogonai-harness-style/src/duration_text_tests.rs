use std::time::Duration;

use super::seconds;

#[test]
fn whole_and_fractional_seconds_read_with_two_decimals() {
    assert_eq!(seconds(Duration::ZERO), "0.00s");
    assert_eq!(seconds(Duration::from_millis(4_200)), "4.20s");
    assert_eq!(seconds(Duration::from_millis(61_005)), "61.01s");
    assert_eq!(seconds(Duration::from_millis(994)), "0.99s");
    assert_eq!(seconds(Duration::from_millis(995)), "1.00s");
}
