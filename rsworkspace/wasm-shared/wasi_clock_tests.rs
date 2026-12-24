use super::*;

#[test]
fn a_wait_uses_monotonic_nanos_without_wrapping() {
    assert_eq!(wait_nanos(Duration::from_millis(10)), 10_000_000);
    assert_eq!(wait_nanos(Duration::MAX), u64::MAX);
}
