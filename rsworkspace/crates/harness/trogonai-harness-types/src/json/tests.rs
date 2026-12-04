use super::*;

#[test]
fn a_complete_document_of_any_root_type_is_accepted() {
    for text in [
        "  {\"first\":1,\"second\":1e+02} \n",
        "[1,{\"nested\":true}]",
        "null",
        "true",
        "42",
        "\"text\"",
        "{}",
    ] {
        assert!(is_strict_document(text), "{text} should parse");
    }
}

#[test]
fn malformed_or_trailing_content_is_refused() {
    for text in ["{]", "{} trailing", "", "{\"a\":1", "1 2"] {
        assert!(!is_strict_document(text), "{text} should not parse");
    }
}

#[test]
fn a_repeated_key_is_refused_at_any_depth() {
    assert!(!is_strict_document("{\"depth\":1,\"depth\":2}"));
    assert!(!is_strict_document("{\"outer\":{\"a\":1,\"a\":2}}"));
    assert!(!is_strict_document("[{\"a\":1,\"a\":2}]"));
    assert!(
        is_strict_document("{\"outer\":{\"a\":1},\"other\":{\"a\":2}}"),
        "the same key in sibling objects is not a duplicate"
    );
}

#[test]
fn a_fault_locates_truncated_syntax_and_rejected_input() {
    let cut = "{\"request\":{\"action\":\"run\",\"task\":\"Investigate the \\\"slow exit\\\" path";
    assert_eq!(strict_document_fault(cut), Some(DocumentFault::Truncated));
    assert_eq!(strict_document_fault(""), Some(DocumentFault::Truncated));

    let unescaped = "{\"task\":\"say \"hi\" now\"}";
    assert_eq!(
        strict_document_fault(unescaped),
        Some(DocumentFault::Syntax {
            offset: unescaped.find("hi").expect("fixture")
        })
    );

    let trailing = "{\"path\":\"a\",}";
    assert_eq!(
        strict_document_fault(trailing),
        Some(DocumentFault::Syntax {
            offset: trailing.len() - 1
        })
    );

    let second_line = "{\n\"a\":1,\n\"b\" 2}";
    assert_eq!(
        strict_document_fault(second_line),
        Some(DocumentFault::Syntax {
            offset: second_line.find(" 2").expect("fixture") + 1
        })
    );

    assert_eq!(
        strict_document_fault("{\"path\":\"a\",\"path\":\"b\"}"),
        Some(DocumentFault::RejectedValue)
    );
    assert_eq!(strict_document_fault("{\"path\":\"a\"}"), None);
}

#[test]
fn a_fault_offset_never_points_past_the_input() {
    for text in ["{]", "{} trailing", "1 2", "\u{ff}{", "{\"t\":\"\u{e9}\\x\"}", "[1,]"] {
        if let Some(DocumentFault::Syntax { offset }) = strict_document_fault(text) {
            assert!(offset <= text.len(), "{text} reported {offset}");
        }
    }
}

#[test]
fn unbounded_nesting_is_refused_rather_than_overflowing_the_stack() {
    let deep = format!("{}1{}", "[".repeat(2048), "]".repeat(2048));
    assert!(!is_strict_document(&deep));
}
