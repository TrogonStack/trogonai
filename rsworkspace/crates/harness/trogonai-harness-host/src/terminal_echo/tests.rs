use super::*;

#[test]
fn a_host_with_no_terminal_of_its_own_says_so_rather_than_failing_obscurely() {
    assert_eq!(
        NoTerminalEcho.set_echo(true).err(),
        Some(TerminalEchoError::Unsupported)
    );
}
