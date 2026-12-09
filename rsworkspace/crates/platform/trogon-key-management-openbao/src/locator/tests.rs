use super::*;

#[test]
fn segments() {
    for value in ["", "..", "a/b", "a?b", "%2f"] {
        assert!(Locator::new(value.into(), "key".into()).is_err());
    }
    assert!(Locator::new("transit".into(), "key".into()).is_ok());
}
