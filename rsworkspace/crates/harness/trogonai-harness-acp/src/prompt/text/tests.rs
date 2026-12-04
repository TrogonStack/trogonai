use super::*;

#[test]
fn clean_text_is_borrowed_rather_than_copied() {
    let clean = "plain **markdown** text\n";
    let untouched = strip_ansi(clean);
    assert!(matches!(untouched, Cow::Borrowed(_)));
    assert_eq!(clean, untouched);
}

#[test]
fn colour_is_dropped_and_a_hyperlink_keeps_its_target() {
    let stripped = strip_ansi("\x1b[31mred\x1b[0m and \x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\");
    assert_eq!("red and [link](https://example.com)", stripped);
    assert!(!stripped.contains('\x1b'));
}

#[test]
fn a_hyperlink_with_params_keeps_only_its_target() {
    assert_eq!(
        "[Zig downloads](https://ziglang.org/download/) ready",
        strip_ansi("\x1b]8;id=trogonai-1;https://ziglang.org/download/\x1b\\Zig downloads\x1b]8;;\x1b\\ ready")
    );
}

#[test]
fn a_bell_terminated_hyperlink_reads_the_same_as_a_string_terminated_one() {
    assert_eq!(
        "[docs](https://example.com)",
        strip_ansi("\x1b]8;;https://example.com\x07docs\x1b]8;;\x07")
    );
}

#[test]
fn a_span_left_open_by_a_chunk_boundary_still_closes() {
    assert_eq!(
        "[split chunk](https://example.com)",
        strip_ansi("\x1b]8;;https://example.com\x1b\\split chunk")
    );
}

#[test]
fn a_second_open_inside_an_open_span_does_not_nest_a_bracket() {
    assert_eq!(
        "[one two](https://one.test)",
        strip_ansi("\x1b]8;;https://one.test\x1b\\one \x1b]8;;https://two.test\x1b\\two\x1b]8;;\x1b\\")
    );
}

#[test]
fn an_osc8_body_with_no_separator_is_not_a_link() {
    assert_eq!(None, parse_osc8_link("\x1b]8;\x1b\\", 0));
}

#[test]
fn an_osc_sequence_that_is_not_a_hyperlink_is_dropped_whole() {
    assert_eq!("before after", strip_ansi("before \x1b]0;window title\x07after"));
}

#[test]
fn text_beyond_the_end_of_the_input_starts_no_link() {
    assert_eq!(None, parse_osc8_link("abc", 9));
}

#[test]
fn multibyte_text_around_an_escape_survives_intact() {
    assert_eq!("héllo wörld", strip_ansi("h\x1b[1mé\x1b[0mllo wörld"));
}
