use super::*;

#[test]
fn a_host_with_no_terminal_of_its_own_says_so_rather_than_dropping_the_frame() {
    assert_eq!(
        NoTerminalOutput.write_all(b"\x1b[?1049l").err(),
        Some(TerminalOutputError::Unsupported)
    );
}

#[cfg(feature = "memory")]
#[test]
fn a_capturing_terminal_keeps_every_write_in_the_order_it_arrived() {
    let terminal = CapturingTerminalOutput::new();
    terminal.write_all(b"\x1b[1;1H").expect("capturing never fails");
    terminal.write_all(b"hello").expect("capturing never fails");
    assert_eq!(
        terminal.written_text().expect("escapes and text are UTF-8"),
        "\x1b[1;1Hhello"
    );
}
