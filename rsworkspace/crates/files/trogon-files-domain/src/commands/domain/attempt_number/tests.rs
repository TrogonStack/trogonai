use super::*;

#[test]
fn attempts_start_at_one_and_advance() {
    assert_eq!(AttemptNumber::new(0), Err(AttemptNumberError::Zero));
    assert_eq!(AttemptNumber::FIRST.get(), 1);
    assert_eq!(AttemptNumber::FIRST.next().unwrap().get(), 2);
    assert_eq!(
        AttemptNumber::new(u32::MAX).unwrap().next(),
        Err(AttemptNumberError::Exhausted)
    );
}
