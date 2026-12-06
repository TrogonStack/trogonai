use std::time::{Duration, UNIX_EPOCH};

use super::epoch_secs;

#[test]
fn a_time_after_the_epoch_reads_as_whole_seconds() {
    assert_eq!(epoch_secs(UNIX_EPOCH + Duration::from_millis(5_900)).ok(), Some(5));
}

#[test]
fn a_time_before_the_epoch_is_an_error() {
    assert!(epoch_secs(UNIX_EPOCH - Duration::from_secs(1)).is_err());
}
