use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput, TerminalInputError, TerminalPoll};
use trogonai_harness_host::terminal_output::{TerminalFrameWriteError, TerminalOutput};

#[test]
fn a_test_process_whose_streams_are_pipes_is_not_taken_for_a_terminal() {
    match NativeTerminalMode::new().ensure_interactive() {
        Ok(()) => {}
        Err(error) => assert_eq!(error, TerminalModeError::NotATerminal),
    }
}

// Nothing here calls `enter_raw`. `cargo test` hands a test process the
// terminal that started it as standard input, so entering raw mode would
// turn `ISIG` off on the person's own terminal for as long as the guard
// lives, and a test that panicked before the guard dropped would leave it
// that way. `crate::pty`'s tests drive `tcsetattr` against a pty they
// opened themselves, which is where attribute changes belong.

#[test]
fn a_cursor_reply_is_consumed_and_the_next_byte_stays_user_input() {
    /// A terminal that answers the probe and then has one typed byte waiting.
    struct ScriptedTerminal {
        written: Mutex<Vec<u8>>,
        pending: Mutex<VecDeque<u8>>,
    }

    impl TerminalOutput for ScriptedTerminal {
        fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
            self.written
                .lock()
                .expect("probe output unpoisoned")
                .extend_from_slice(bytes);
            Ok(())
        }
    }

    impl TerminalInput for ScriptedTerminal {
        fn poll_input(&self, _timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
            Ok(if self.pending.lock().expect("probe input unpoisoned").is_empty() {
                TerminalPoll::default()
            } else {
                TerminalPoll::readable()
            })
        }

        fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
            let mut pending = self.pending.lock().expect("probe input unpoisoned");
            if out.is_empty() || pending.is_empty() {
                return Ok(0);
            }
            out[0] = pending.pop_front().expect("pending was non-empty");
            Ok(1)
        }
    }

    let terminal = ScriptedTerminal {
        written: Mutex::new(Vec::new()),
        pending: Mutex::new(VecDeque::from(b"\x1b[12;4Rx".to_vec())),
    };
    let reply = super::exchange_io(
        &terminal,
        &terminal,
        CURSOR_POSITION_QUERY,
        Duration::from_secs(2),
        |bytes| parse_cursor_position(bytes).is_some(),
    )
    .expect("the cursor probe receives a reply");

    assert_eq!(
        terminal.written.lock().expect("probe output unpoisoned").as_slice(),
        CURSOR_POSITION_QUERY
    );
    assert_eq!(reply, b"\x1b[12;4R");
    assert_eq!(parse_cursor_position(&reply), TerminalPosition::new(12, 4));

    let mut user = [0u8; 1];
    let read = terminal.read(&mut user).expect("the following byte is still readable");
    assert_eq!(read, 1);
    assert_eq!(user[0], b'x');
}

#[test]
fn a_background_reply_is_consumed_and_the_next_byte_stays_user_input() {
    struct ScriptedTerminal {
        written: Mutex<Vec<u8>>,
        pending: Mutex<VecDeque<u8>>,
    }

    impl TerminalOutput for ScriptedTerminal {
        fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
            self.written
                .lock()
                .expect("probe output unpoisoned")
                .extend_from_slice(bytes);
            Ok(())
        }
    }

    impl TerminalInput for ScriptedTerminal {
        fn poll_input(&self, _timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
            Ok(if self.pending.lock().expect("probe input unpoisoned").is_empty() {
                TerminalPoll::default()
            } else {
                TerminalPoll::readable()
            })
        }

        fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
            let mut pending = self.pending.lock().expect("probe input unpoisoned");
            if out.is_empty() || pending.is_empty() {
                return Ok(0);
            }
            out[0] = pending.pop_front().expect("pending was non-empty");
            Ok(1)
        }
    }

    let terminal = ScriptedTerminal {
        written: Mutex::new(Vec::new()),
        pending: Mutex::new(VecDeque::from(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\x".to_vec())),
    };
    let reply = super::exchange_io(
        &terminal,
        &terminal,
        BACKGROUND_COLOR_QUERY,
        Duration::from_secs(2),
        |bytes| bytes.ends_with(b"\x07") || bytes.ends_with(b"\x1b\\"),
    )
    .expect("the background probe receives a reply");

    assert_eq!(
        terminal.written.lock().expect("probe output unpoisoned").as_slice(),
        BACKGROUND_COLOR_QUERY
    );
    let background = parse_terminal_background(&reply).expect("a background color");
    assert!(background.light);
    assert_eq!(background.rgb.red, 0xff);
    assert_eq!(background.rgb.green, 0xff);
    assert_eq!(background.rgb.blue, 0xff);

    let mut user = [0u8; 1];
    let read = terminal.read(&mut user).expect("the following byte is still readable");
    assert_eq!(read, 1);
    assert_eq!(user[0], b'x');
}
