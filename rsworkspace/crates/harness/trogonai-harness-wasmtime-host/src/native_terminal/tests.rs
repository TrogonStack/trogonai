//! Unit tests.

use super::*;

#[test]
fn non_terminal_process_reports_precise_size_or_real_dimensions() {
    match NativeTerminal::new().size() {
        Ok(size) => assert!(size.columns > 0 && size.rows > 0),
        Err(error) => assert_eq!(error, terminal_host::TerminalError::InvalidSize),
    }
}

#[test]
fn an_empty_title_hands_the_terminal_its_own_title_back() {
    assert_eq!(title_sequence(""), b"\x1b]2;\x07".to_vec());
    assert_eq!(
        title_sequence("claude-sonnet"),
        b"\x1b]2;trogonai-agent claude-sonnet\x07".to_vec()
    );
}

#[test]
fn a_probe_that_misses_its_deadline_is_not_reported_as_a_cursor() {
    assert_eq!(
        probe_error(TerminalProbeError::TimedOut),
        terminal_host::TerminalError::TimedOut
    );
    assert_eq!(
        probe_error(TerminalProbeError::Unsupported),
        terminal_host::TerminalError::Unavailable
    );
    assert_eq!(
        probe_error(TerminalProbeError::InvalidResponse),
        terminal_host::TerminalError::Failed
    );
}
