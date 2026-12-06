use super::*;

#[test]
fn a_hangup_and_a_poll_error_are_both_a_terminal_with_nothing_more_coming() {
    assert!(TerminalPoll::hung_up().is_closed());
    assert!(TerminalPoll::errored().is_closed());
    assert!(!TerminalPoll::readable().is_closed());
    assert!(!TerminalPoll::default().is_closed());
    assert!(!TerminalPoll::default().is_readable());
}

#[test]
fn a_terminal_may_have_a_byte_waiting_and_be_hung_up_in_the_same_answer() {
    let poll = TerminalPoll::new(true, true, false);
    assert!(poll.is_readable());
    assert!(poll.is_closed());
}

#[test]
fn a_host_with_no_terminal_of_its_own_says_so_rather_than_reporting_silence() {
    assert_eq!(
        NoTerminalInput.poll_input(PollTimeout::Immediate).err(),
        Some(TerminalInputError::Unsupported)
    );
    assert_eq!(
        NoTerminalInput.read(&mut [0u8; 1]).err(),
        Some(TerminalInputError::Unsupported)
    );
}

#[cfg(feature = "memory")]
#[test]
fn a_scripted_terminal_sends_its_bytes_once_and_remembers_how_it_was_asked() {
    let terminal = ScriptedTerminalInput::new(b"ab");
    assert_eq!(
        terminal.poll_input(PollTimeout::Immediate),
        Ok(TerminalPoll::readable())
    );

    let mut out = [0u8; 4];
    assert_eq!(terminal.read(&mut out), Ok(2));
    assert_eq!(&out[..2], b"ab");

    assert_eq!(terminal.poll_input(PollTimeout::Forever), Ok(TerminalPoll::default()));
    assert_eq!(terminal.read(&mut out), Ok(0));
    assert_eq!(
        terminal.polled_timeouts(),
        vec![PollTimeout::Immediate, PollTimeout::Forever]
    );
}

#[cfg(feature = "memory")]
#[test]
fn a_terminal_that_closes_reports_itself_gone_once_its_bytes_are_read() {
    let terminal = ScriptedTerminalInput::closing(b"a");
    assert!(
        terminal
            .poll_input(PollTimeout::Immediate)
            .expect("a scripted poll always answers")
            .is_readable()
    );
    assert_eq!(terminal.read(&mut [0u8; 1]), Ok(1));
    assert!(
        terminal
            .poll_input(PollTimeout::Immediate)
            .expect("a scripted poll always answers")
            .is_closed()
    );
}
