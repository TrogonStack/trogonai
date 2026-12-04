use trogonai_harness_host::terminal_input::ScriptedTerminalInput;

use super::*;

#[test]
fn an_empty_read_is_ignored() {
    let terminal = ScriptedTerminalInput::new(b"");
    let read = read_key_sequence(&terminal).expect("reading nothing succeeds");
    assert!(read.as_bytes().is_empty());
}

#[test]
fn a_complete_arrow_key_arrives_in_one_read() {
    let terminal = ScriptedTerminalInput::new(b"\x1b[A");
    let read = read_key_sequence(&terminal).expect("reading an arrow succeeds");
    assert_eq!(read.as_bytes(), b"\x1b[A");
}

#[test]
fn an_enter_key_needs_no_escape_wait() {
    let terminal = ScriptedTerminalInput::new(b"\r");
    let read = read_key_sequence(&terminal).expect("reading enter succeeds");
    assert_eq!(read.as_bytes(), b"\r");
}

#[test]
fn a_lone_escape_stops_without_waiting_for_more() {
    let terminal = ScriptedTerminalInput::new(b"\x1b");
    let read = read_key_sequence(&terminal).expect("reading escape succeeds");
    assert_eq!(read.as_bytes(), b"\x1b");
    assert_eq!(terminal.polled_timeouts(), vec![PollTimeout::Until(ESCAPE_POLL)]);
}

#[test]
fn a_poll_that_waits_for_nothing_answers_at_once_whatever_this_process_inherited() {
    // Whether a test process's standard input has a byte waiting is not
    // something to assert, so this pins only that the seam reaches
    // `poll(2)` with a zero timeout and comes back rather than blocking.
    let poll = NativeTerminalInput::new()
        .poll_input(PollTimeout::Immediate)
        .expect("polling a descriptor this process holds does not fail");
    // Nothing is asserted about the flags themselves; reading them is
    // what proves the answer came back.
    let _ = poll.is_readable() || poll.is_closed();
}

// Nothing here calls `read`. `cargo test` hands a test process the
// terminal that started it as standard input, so a read would take a
// keystroke meant for whatever runs next, and a read on an empty pipe
// would block the suite.
