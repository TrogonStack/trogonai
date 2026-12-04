use super::*;

#[test]
fn text_that_ends_early_is_not_text_this_domain_carries() {
    assert!(bounded_text("ls -la", 16));
    assert!(!bounded_text("", 16));
    assert!(!bounded_text("aaaaaaaaaaaaaaaaa", 16));
    assert!(!bounded_text("ls\0-la", 16));
}
