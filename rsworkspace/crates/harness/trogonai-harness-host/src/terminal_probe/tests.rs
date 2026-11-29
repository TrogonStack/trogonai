use super::*;

#[test]
fn cursor_parser_finds_a_report_surrounded_by_other_bytes() {
    assert_eq!(
        parse_cursor_position(b"noise\x1b[42;7Rtail"),
        TerminalPosition::new(42, 7)
    );
}

#[test]
fn cursor_parser_rejects_zero_and_garbage_coordinates() {
    for reply in [
        b"garbage".as_slice(),
        b"\x1b[0;1R",
        b"\x1b[1;0R",
        b"\x1b[;1R",
        b"\x1b[1;R",
    ] {
        assert_eq!(parse_cursor_position(reply), None, "{reply:?}");
    }
}

#[test]
fn background_parser_accepts_both_terminators_and_component_widths() {
    let white = parse_terminal_background(b"\x1b]11;rgb:f/f/f\x07").expect("white");
    assert!(white.light);
    assert_eq!(white.rgb.red, 0xff);

    let black = parse_terminal_background(b"\x1b]11;rgb:0000/0000/0000\x1b\\").expect("black");
    assert!(!black.light);
    assert_eq!(black.rgb.red, 0);
}
