use super::*;

#[test]
fn only_the_two_refusals_are_refusals() {
    assert!(HttpStatus::new(401).denies_access());
    assert!(HttpStatus::new(403).denies_access());
    assert!(!HttpStatus::new(402).denies_access());
    assert!(!HttpStatus::new(503).denies_access());
}
