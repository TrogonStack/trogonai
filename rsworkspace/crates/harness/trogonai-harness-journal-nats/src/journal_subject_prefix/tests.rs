use super::*;

#[test]
fn a_prefix_is_literal_tokens() {
    assert_eq!(
        JournalSubjectPrefix::new("journals.i1").unwrap().as_str(),
        "journals.i1"
    );
    for prefix in ["", "a..b", ".a", "a."] {
        assert_eq!(
            JournalSubjectPrefix::new(prefix),
            Err(JournalSubjectPrefixError::EmptyToken),
            "{prefix}"
        );
    }
    for prefix in ["a.*", "a.>", "a b"] {
        assert_eq!(
            JournalSubjectPrefix::new(prefix),
            Err(JournalSubjectPrefixError::NotLiteral),
            "{prefix}"
        );
    }
}
