use super::*;

#[test]
fn storage_errors_are_not_missing_issues() {
    let storage = Error::msg("jetstream unavailable");
    assert!(!is_missing(&storage));
    assert!(!is_unavailable(&storage));
}
