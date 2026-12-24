use super::*;

#[test]
fn runtime_generations_are_never_reused() {
    let first = allocate_runtime_generation();
    let second = allocate_runtime_generation();
    assert_ne!(first, second);
    assert!(second > first);
}

#[test]
fn legacy_url_runtime_generations_are_never_reused() {
    let first = allocate_legacy_url_runtime_generation();
    let second = allocate_legacy_url_runtime_generation();
    assert_ne!(first, second);
    assert!(second > first);
}
