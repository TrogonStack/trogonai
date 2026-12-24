use super::*;

#[test]
fn a_preview_is_the_first_line_with_the_surrounding_blanks_gone() {
    assert_eq!(preview(" \t\nfirst\nsecond\n ", 128), "first");
    assert_eq!(preview("first\r\nsecond", 128), "first");
    assert_eq!(preview("  borrowed  ", 128), "borrowed");
}

#[test]
fn a_preview_clamps_by_bytes_but_never_inside_a_character() {
    assert_eq!(preview("abcdef", 4), "abcd");
    assert_eq!(
        preview("aé", 2),
        "a",
        "the ceiling lands inside the two bytes of é, so é does not appear at all"
    );
    assert_eq!(preview("aé", 3), "aé");
}

#[test]
fn a_terminal_preview_keeps_the_text_and_drops_the_control_of_it() {
    assert_eq!(
        terminal_preview(
            "hi \x1b[31mred\x1b[0m \x1b]8;;https://example.com\x07link\x1b]8;;\x07\nnext",
            64,
        ),
        "hi red link",
    );
}

#[test]
fn a_control_character_a_terminal_would_act_on_cannot_survive_a_preview() {
    assert_eq!(terminal_preview("a\tb\u{7f}c\u{1}d", 64), "a b?c?d");
    assert_eq!(
        terminal_preview("bell\x07here", 64),
        "bell?here",
        "a bare bell is not an escape sequence and is reported rather than dropped"
    );
}

#[test]
fn an_unterminated_escape_takes_the_rest_of_the_line_with_it() {
    assert_eq!(terminal_preview("before\x1b[31", 64), "before");
    assert_eq!(terminal_preview("before\x1b", 64), "before");
}

#[test]
fn a_json_preview_reports_the_shape_and_none_of_the_values() {
    let redacted = redacted_json_preview(r#"{"path":"secret.txt","content":"very secret","nested":{"token":"abc"}}"#);
    assert!(redacted.contains(r#""path":<string_bytes=10>"#), "{redacted}");
    assert!(redacted.contains(r#""content":<string_bytes=11>"#), "{redacted}");
    for secret in ["secret.txt", "very secret", "abc"] {
        assert!(!redacted.contains(secret), "{redacted} leaked {secret}");
    }
}

#[test]
fn a_keyless_json_preview_reports_neither_the_names_nor_the_values() {
    let keyless = keyless_json_preview(
        r#"{"TROGONAI_DYNAMIC_PATH":"secret.txt","TROGONAI_DYNAMIC_CONTENT":"very secret","nested":{"TROGONAI_DYNAMIC_TOKEN":"abc"}}"#,
    );
    assert!(keyless.contains("<object_fields=3 values=["), "{keyless}");
    for secret in [
        "TROGONAI_DYNAMIC_PATH",
        "TROGONAI_DYNAMIC_CONTENT",
        "TROGONAI_DYNAMIC_TOKEN",
        "secret.txt",
        "very secret",
        "abc",
    ] {
        assert!(!keyless.contains(secret), "{keyless} leaked {secret}");
    }
}

#[test]
fn an_empty_body_and_an_unparseable_one_are_told_apart() {
    assert_eq!(redacted_json_preview(""), "<empty>");
    assert_eq!(keyless_json_preview(""), "<empty>");
    assert_eq!(redacted_json_preview("{not json"), "<invalid-json bytes=9>");
}

#[test]
fn a_preview_stops_naming_fields_after_six_of_them() {
    let body = r#"{"a":1,"b":1,"c":1,"d":1,"e":1,"f":1,"g":1,"h":1}"#;
    assert_eq!(
        redacted_json_preview(body),
        r#"{"a":<number>,"b":<number>,"c":<number>,"d":<number>,"e":<number>,"f":<number>,...}"#,
    );
    assert_eq!(
        keyless_json_preview(body),
        "<object_fields=8 values=[<number>,<number>,<number>,<number>,<number>,<number>,...]>",
    );
}

#[test]
fn a_deep_object_is_counted_rather_than_descended_into() {
    assert_eq!(
        redacted_json_preview(r#"{"a":{"b":{"c":1,"d":2}}}"#),
        r#"{"a":{"b":<object_fields=2>}}"#,
    );
}

#[test]
fn every_kind_of_value_has_a_shape_of_its_own() {
    assert_eq!(
        redacted_json_preview(r#"{"s":"xy","n":1.5,"b":true,"z":null,"a":[1,2,3],"o":{}}"#),
        r#"{"s":<string_bytes=2>,"n":<number>,"b":<bool>,"z":<null>,"a":<array_len=3>,"o":{}}"#,
    );
}

#[test]
fn an_empty_object_names_no_values_at_all() {
    assert_eq!(keyless_json_preview("{}"), "<object_fields=0>");
}

#[test]
fn a_parsed_value_previews_the_same_way_an_unparsed_body_does() {
    let body = r#"{"k":"secret"}"#;
    let value: Value = serde_json::from_str(body).expect("valid JSON");
    assert_eq!(keyless_value_preview(&value), keyless_json_preview(body));
}
