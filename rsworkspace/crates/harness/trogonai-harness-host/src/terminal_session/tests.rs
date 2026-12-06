use super::*;

#[test]
fn a_host_with_no_terminals_says_so_rather_than_failing_obscurely() {
    let opened = futures_executor::block_on(
        NoTerminalSessions.open(TerminalLaunch::bare(Command::new("bash"), TerminalSize::new(24, 80))),
    );
    assert_eq!(opened.err(), Some(TerminalSessionError::Unsupported));
}
