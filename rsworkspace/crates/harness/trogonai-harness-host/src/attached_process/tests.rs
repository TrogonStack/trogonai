use super::*;

#[test]
fn a_short_stream_joins_without_repeating_bytes_the_head_and_tail_share() {
    let mut capture = StderrCapture::new(8, 8);
    capture.push(b"0123456789AB");
    assert_eq!(capture.joined(b"|"), b"0123456789AB");
    let mut tiny = StderrCapture::new(64, 64);
    tiny.push(b"reason\n");
    assert_eq!(tiny.joined(b"|"), b"reason\n");
}

#[test]
fn a_long_stream_joins_head_marker_and_tail() {
    let mut capture = StderrCapture::new(4, 4);
    capture.push(b"head-middle-tail");
    assert_eq!(capture.joined(b"|"), b"head|tail");
}

#[test]
fn a_host_that_holds_nothing_open_says_which_command_it_refused() {
    let refused = futures_executor::block_on(NoAttachedProcesses.attach(Command::new("mcp-server")));
    let Err(ProcessError::SpawnFailed(message)) = refused else {
        panic!("a host with no processes refuses the spawn");
    };
    assert!(message.contains("mcp-server"), "{message}");
}

#[test]
fn a_capture_within_both_budgets_keeps_everything_and_omits_nothing() {
    let mut capture = StderrCapture::new(16, 16);
    capture.push(b"boom");
    assert_eq!(capture.head(), b"boom");
    assert_eq!(capture.tail(), b"boom");
    assert!(!capture.omitted());
}

#[test]
fn a_capture_past_both_budgets_keeps_the_start_and_the_newest_end() {
    let mut capture = StderrCapture::new(4, 4);
    capture.push(b"abcdefghijklmnop");
    assert_eq!(capture.head(), b"abcd");
    assert_eq!(capture.tail(), b"mnop");
    assert!(capture.omitted());
}

#[test]
fn a_capture_fed_one_byte_at_a_time_keeps_the_same_ends() {
    let mut capture = StderrCapture::new(4, 4);
    for byte in b"abcdefghijklmnop" {
        capture.push(&[*byte]);
    }
    assert_eq!(capture.head(), b"abcd");
    assert_eq!(capture.tail(), b"mnop");
}

#[test]
fn a_child_nobody_overrides_diagnostics_for_has_nothing_to_say() {
    struct Silent;

    #[async_trait]
    impl AttachedProcess for Silent {
        async fn write(&mut self, _bytes: &[u8]) -> Result<(), ProcessError> {
            Ok(())
        }
        async fn close_input(&mut self) {}
        async fn terminate(&mut self) {}
        async fn reap(&mut self) -> Option<ExitStatus> {
            None
        }
    }

    assert_eq!(Silent.diagnostics(), ChildDiagnostics::default());
}
