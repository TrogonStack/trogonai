use super::*;

#[test]
fn indentation_is_spaces_and_tabs_and_nothing_else() {
    assert_eq!(left_trim("  \there"), "here");
    assert_eq!(left_trim("here  "), "here  ");
    assert_eq!(left_trim("\n here"), "\n here");
    assert_eq!(left_trim("   "), "");
}

#[test]
fn a_line_of_nothing_but_indentation_is_blank() {
    assert!(is_blank_line(""));
    assert!(is_blank_line(" \t \t"));
    assert!(!is_blank_line(" . "));
    assert!(!is_blank_line("\n"), "a newline is not indentation");
}

#[test]
fn a_word_byte_is_what_emphasis_will_not_open_inside_of() {
    assert!(is_word_byte(b'a'));
    assert!(is_word_byte(b'Z'));
    assert!(is_word_byte(b'7'));
    assert!(is_word_byte(b'_'));
    assert!(!is_word_byte(b'-'));
    assert!(!is_word_byte(b' '));
}

#[test]
fn a_sentence_ending_is_not_part_of_the_url_before_it() {
    for byte in *b".,;:!?" {
        assert!(is_trailing_url_punctuation(byte));
    }
    assert!(!is_trailing_url_punctuation(b'/'));
    assert!(!is_trailing_url_punctuation(b')'));
}

#[test]
fn a_bare_url_may_also_shed_emphasis_markers_at_its_tail() {
    for byte in *b"*_~" {
        assert!(is_trailing_bare_url_byte(byte));
    }
    assert!(!is_trailing_bare_url_byte(b'/'));
}

#[test]
fn inline_spaces_are_only_spaces_and_tabs() {
    assert_eq!(skip_inline_spaces("  \tx", 0), 3);
    assert_eq!(skip_inline_spaces("x", 0), 0);
}

#[test]
fn one_backslash_escapes_and_two_escape_each_other() {
    assert!(is_escaped_punctuation_at(r"\*", 1));
    assert!(
        !is_escaped_punctuation_at(r"\\*", 2),
        "the first backslash escaped the second"
    );
    assert!(is_escaped_punctuation_at(r"\\\*", 3));
}

#[test]
fn nothing_is_escaped_at_the_start_or_past_the_end_or_when_it_is_not_punctuation() {
    assert!(!is_escaped_punctuation_at("*", 0));
    assert!(!is_escaped_punctuation_at(r"\*", 2));
    assert!(!is_escaped_punctuation_at(r"\a", 1));
}

#[test]
fn unescaping_keeps_what_was_escaped_and_drops_the_backslash() {
    assert_eq!(without_punctuation_escapes(r"a \* b"), "a * b");
    assert_eq!(without_punctuation_escapes(r"\\"), r"\");
    assert_eq!(without_punctuation_escapes(r"\_\_bold\_\_"), "__bold__");
}

#[test]
fn text_with_nothing_escaped_in_it_is_handed_back_as_it_stands() {
    let plain = r"a backslash \a and a star *";

    assert!(matches!(without_punctuation_escapes(plain), Cow::Borrowed(_)));
    assert_eq!(without_punctuation_escapes(plain), plain);
}

#[test]
fn unescaping_leaves_text_past_the_ascii_range_intact() {
    assert_eq!(without_punctuation_escapes(r"caf\é"), r"caf\é");
    assert_eq!(without_punctuation_escapes(r"caf\* é"), "caf* é");
}

#[test]
fn a_trailing_backslash_is_a_break_only_when_a_line_follows_it() {
    assert_eq!(without_hard_break_marker(r"line\", LineTermination::Newline), "line");
    assert_eq!(
        without_hard_break_marker(r"line\", LineTermination::EndOfInput),
        r"line\",
        "there is no line to break onto yet"
    );
}

#[test]
fn an_even_run_of_backslashes_is_a_literal_backslash_and_not_a_break() {
    assert_eq!(
        without_hard_break_marker(r"line\\", LineTermination::Newline),
        r"line\\"
    );
    assert_eq!(
        without_hard_break_marker(r"line\\\", LineTermination::Newline),
        r"line\\"
    );
    assert_eq!(without_hard_break_marker("", LineTermination::Newline), "");
}

#[test]
fn emphasis_opens_on_a_run_of_exactly_the_length_asked_about() {
    assert!(is_underscore_open("_a_", 0, UnderscoreRun::Single));
    assert!(!is_underscore_open("__a__", 0, UnderscoreRun::Single));
    assert!(is_underscore_open("__a__", 0, UnderscoreRun::Double));
    assert!(!is_underscore_open("___a___", 0, UnderscoreRun::Double));
}

#[test]
fn emphasis_never_opens_inside_a_word() {
    assert!(!is_underscore_open("snake_case", 5, UnderscoreRun::Single));
    assert!(is_underscore_open("a -_b_", 3, UnderscoreRun::Single));
}

#[test]
fn emphasis_never_opens_onto_a_space_or_off_the_end() {
    assert!(!is_underscore_open("_ a", 0, UnderscoreRun::Single));
    assert!(!is_underscore_open("_", 0, UnderscoreRun::Single));
}

#[test]
fn emphasis_closes_on_a_word_and_not_after_a_space() {
    assert!(is_underscore_close("_a_", 2, UnderscoreRun::Single));
    assert!(!is_underscore_close("_a _", 3, UnderscoreRun::Single));
    assert!(!is_underscore_close("_a_b", 2, UnderscoreRun::Single));
    assert!(!is_underscore_close("_a", 0, UnderscoreRun::Single));
}

#[test]
fn a_closer_is_looked_for_past_the_opener() {
    assert_eq!(
        find_underscore_close("_word_ and more", 1, UnderscoreRun::Single),
        Some(5)
    );
    assert_eq!(find_underscore_close("_never closed", 1, UnderscoreRun::Single), None);
}

#[test]
fn an_underscore_inside_a_code_span_closes_nothing() {
    assert_eq!(
        find_underscore_close("_a `b_c` d_ e", 1, UnderscoreRun::Single),
        Some(10)
    );
}

#[test]
fn a_trailing_newline_ends_the_last_line_rather_than_opening_one() {
    assert_eq!(nth_line("a\nb\n", 0), Some("a"));
    assert_eq!(nth_line("a\nb\n", 1), Some("b"));
    assert_eq!(nth_line("a\nb\n", 2), None);
    assert_eq!(nth_line("a\nb", 1), Some("b"));
    assert_eq!(nth_line("", 0), None);
}

#[test]
fn a_line_is_handed_back_as_it_stands() {
    assert_eq!(nth_line("a\r\nb", 0), Some("a\r"));
    assert_eq!(nth_line("\n\nb", 1), Some(""));
}

#[test]
fn a_run_is_as_long_as_the_marker_it_names() {
    assert_eq!(UnderscoreRun::Single.markers(), 1);
    assert_eq!(UnderscoreRun::Double.markers(), 2);
}
