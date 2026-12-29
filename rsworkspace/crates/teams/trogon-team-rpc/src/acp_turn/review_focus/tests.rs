use super::ReviewFocus;

#[test]
fn only_fixed_choices_bind() {
    assert_eq!(ReviewFocus::parse("correctness"), Some(ReviewFocus::Correctness));
    assert_eq!(ReviewFocus::parse("security"), Some(ReviewFocus::Security));
    assert_eq!(ReviewFocus::parse("performance"), Some(ReviewFocus::Performance));
    assert_eq!(ReviewFocus::parse("decline"), None);
    assert_eq!(ReviewFocus::parse("Correctness"), None);
    assert_eq!(ReviewFocus::parse(""), None);
    assert_eq!(ReviewFocus::parse("correctness "), None);
}

#[test]
fn wire_values_round_trip() {
    for focus in [
        ReviewFocus::Correctness,
        ReviewFocus::Security,
        ReviewFocus::Performance,
    ] {
        assert_eq!(ReviewFocus::parse(focus.as_str()), Some(focus));
        assert!(focus.instruction().contains(focus.as_str()));
        assert!(focus.instruction().contains("does not grant tools"));
        assert!(
            !focus.instruction().contains("TeamToolPermissionService"),
            "review focus must never imply session tool permissions"
        );
    }
}
