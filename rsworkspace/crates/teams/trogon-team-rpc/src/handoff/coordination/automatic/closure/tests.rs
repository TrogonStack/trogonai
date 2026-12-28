use super::delivery_failed;
use chrono::{DateTime, TimeDelta};

#[test]
fn request_deadline_is_inclusive_even_after_presentation() {
    let deadline = DateTime::UNIX_EPOCH;
    let earlier = deadline - TimeDelta::milliseconds(1);
    for status in ["accepted", "queued", "prepared", "acknowledged"] {
        assert!(!delivery_failed(status, earlier, deadline));
        assert!(delivery_failed(status, deadline, deadline));
    }
    assert!(delivery_failed("unavailable", earlier, deadline));
    assert!(delivery_failed("expired", earlier, deadline));
}
