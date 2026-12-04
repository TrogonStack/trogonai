use super::*;

#[test]
fn a_first_line_introduction_is_dropped() {
    assert_eq!(
        sanitize_assistant_text(" \tI'm Trogonai, your local coding assistant.\n\n  Here is the answer.\n"),
        "Here is the answer."
    );
}

#[test]
fn an_introduction_with_nothing_after_it_survives() {
    let only = "I'm Trogonai, your local coding assistant.";
    assert_eq!(sanitize_assistant_text(only), only);
}

#[test]
fn ordinary_text_is_only_trimmed() {
    assert_eq!(sanitize_assistant_text("\n first\nsecond \n"), "first\nsecond");
}

#[test]
fn blank_input_stays_blank() {
    assert_eq!(sanitize_assistant_text(" \n\t "), "");
}

#[test]
fn trimming_is_limited_to_the_four_contract_bytes() {
    for input in ["\u{a0}ordinary text\u{a0}", "\u{b}ordinary text\u{b}"] {
        assert_eq!(
            sanitize_assistant_text(input),
            input,
            "Unicode and ASCII whitespace outside the Zig trim set must survive"
        );
    }
}
