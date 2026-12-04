use super::*;

#[test]
fn a_raw_control_byte_inside_a_string_is_escaped() {
    assert_eq!(compact("{\"k\": \"a\nb\"}"), "{\"k\":\"a\\u000ab\"}");
}

#[test]
fn a_raw_control_byte_after_a_backslash_is_still_escaped() {
    let written = compact("{\"k\":\"a\\\nb\"}");
    assert!(!written.contains('\n'));
    assert_eq!(written, "{\"k\":\"a\\\\u000ab\"}");
}

#[test]
fn escaped_quotes_and_backslashes_survive_the_trip() {
    assert_eq!(
        compact("{\"k\": \"say \\\"hi now\\\"\", \"p\": \"x\\\\\", \"q\": 1}"),
        "{\"k\":\"say \\\"hi now\\\"\",\"p\":\"x\\\\\",\"q\":1}"
    );
}

#[test]
fn whitespace_inside_a_string_literal_is_left_alone() {
    assert_eq!(compact("{ \"k\" : \"a b\" }"), "{\"k\":\"a b\"}");
}

#[test]
fn text_outside_the_ascii_range_is_copied_through() {
    assert_eq!(compact("{\"k\": \"héllo → ok\"}"), "{\"k\":\"héllo → ok\"}");
}

#[test]
fn nothing_in_means_nothing_out() {
    assert_eq!(compact(""), "");
}
