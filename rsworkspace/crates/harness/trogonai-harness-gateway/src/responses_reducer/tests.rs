use super::*;

#[test]
fn checked_accumulated_size_accepts_the_bound_and_rejects_overflow() {
    assert_eq!(checked_accumulated_size(6, 1, 7).expect("sum"), 7);
    assert!(checked_accumulated_size(usize::MAX, 1, usize::MAX).is_err());
}
