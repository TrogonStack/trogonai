use super::*;

#[test]
fn accepts_text_within_bounds() {
    assert_eq!(bounded_text("field", "abc", 3).unwrap(), "abc");
}

#[test]
fn refuses_empty_long_and_control_text() {
    assert_eq!(
        bounded_text("field", "", 3),
        Err(TextFieldError::Empty { field: "field" })
    );
    assert_eq!(
        bounded_text("field", "abcd", 3),
        Err(TextFieldError::TooLong { field: "field", max: 3 })
    );
    assert_eq!(
        bounded_text("field", "a\nb", 3),
        Err(TextFieldError::ContainsControlCharacter { field: "field" })
    );
}

#[test]
fn counts_characters_not_bytes() {
    assert!(bounded_text("field", "ééé", 3).is_ok());
}
