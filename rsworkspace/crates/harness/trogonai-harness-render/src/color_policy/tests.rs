use super::*;

#[test]
fn color_parameters_leave_emphasis_hyperlinks_and_controls_intact() {
    let input = b"\x1b[2J\x1b[1;38;2;12;34;56;4mtext\x1b[0m\x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\";
    assert_eq!(
        without_sgr_colors(input),
        b"\x1b[2J\x1b[1;4mtext\x1b[0m\x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\"
    );
    assert_eq!(
        without_sgr_colors(b"\x1b[38:2::12:34:56;1mX\x1b[48;5;2mY"),
        b"\x1b[1mXY"
    );
    assert_eq!(without_sgr_colors(b"\x1b[>4;2m\r\n\x1b[39;49m"), b"\x1b[>4;2m\r\n");
}
