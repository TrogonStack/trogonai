use crate::retry::retry_after_seconds;

#[test]
fn a_retry_after_too_large_to_count_still_asks_for_a_wait() {
    assert_eq!(retry_after_seconds(" 30 \t"), Some(30));
    assert_eq!(retry_after_seconds("99999999999999999999999"), Some(u64::MAX));
    assert_eq!(retry_after_seconds(""), None);
    assert_eq!(retry_after_seconds("   "), None);
    assert_eq!(retry_after_seconds("soon"), None);
    assert_eq!(retry_after_seconds("-1"), None);
}
