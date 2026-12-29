use super::*;

#[test]
fn appended_text_is_bounded_and_plain() {
    let append = |text: &str| CallDecision::Append(text.to_owned()).checked();
    assert!(append("one\n\ttwo").is_ok());
    assert_eq!(append(" "), Err(ModelCallPluginError::Output("blank")));
    assert_eq!(
        append(&"a".repeat(MAX_APPEND_BYTES + 1)),
        Err(ModelCallPluginError::Output("too long"))
    );
    for text in ["a\u{1b}b", "a\u{202e}b", "a\u{2066}b"] {
        assert_eq!(append(text), Err(ModelCallPluginError::Output("control character")));
    }
    assert_eq!(CallDecision::Keep.checked(), Ok(CallDecision::Keep));
}

#[test]
fn a_notice_is_one_short_line() {
    assert_eq!(checked_notice(None), Ok(None));
    assert!(checked_notice(Some("fine".to_owned())).is_ok());
    assert_eq!(
        checked_notice(Some("two\nlines".to_owned())),
        Err(ModelCallPluginError::Output("control character"))
    );
    assert_eq!(
        checked_notice(Some("a".repeat(MAX_NOTICE_BYTES + 1))),
        Err(ModelCallPluginError::Output("too long"))
    );
}
