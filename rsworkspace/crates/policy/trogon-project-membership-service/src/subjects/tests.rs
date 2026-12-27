use super::*;

#[test]
fn the_scope_covers_the_project_prefix() {
    let subjects = MembershipSubjects::new().unwrap();
    assert!(PROJECT_SUBJECT_PREFIX.starts_with(subjects.scope().as_prefix()));
}

#[test]
fn hex_is_lowercase_utf8_bytes() {
    assert_eq!(hex("a.>"), "612e3e");
    assert_eq!(hex("é"), "c3a9");
}
