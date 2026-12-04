use super::*;

fn capture_of(bytes: &[u8], head_capacity: usize, tail_capacity: usize) -> StderrCapture {
    let mut capture = StderrCapture::new(head_capacity, tail_capacity);
    capture.push(bytes);
    capture
}

#[test]
fn a_child_with_nothing_to_add_leaves_the_base_message_alone() {
    assert_eq!(
        describe_stdio_failure("the process was never started", &ChildDiagnostics::default()),
        "the process was never started"
    );
}

#[test]
fn an_exit_code_is_named_alongside_the_base_message() {
    let diagnostics = ChildDiagnostics {
        exit: Some(ExitStatus::Code(1)),
        ..ChildDiagnostics::default()
    };
    assert_eq!(
        describe_stdio_failure("opening the connection ran out of time", &diagnostics),
        "opening the connection ran out of time; the process exited with code 1"
    );
}

#[test]
fn a_signal_is_named_as_a_signal_not_a_code() {
    let diagnostics = ChildDiagnostics {
        exit: Some(ExitStatus::Signal(9)),
        ..ChildDiagnostics::default()
    };
    assert_eq!(
        describe_stdio_failure("base", &diagnostics),
        "base; the process was killed by signal 9"
    );
}

#[test]
fn stderr_within_both_budgets_is_shown_whole_and_untrimmed() {
    let diagnostics = ChildDiagnostics {
        stderr: capture_of(b"missing config file\n", 64, 64),
        ..ChildDiagnostics::default()
    };
    assert_eq!(
        describe_stdio_failure("base", &diagnostics),
        "base; standard error: missing config file"
    );
}

#[test]
fn a_capture_gap_drops_the_partial_word_on_each_side_of_it() {
    let mut capture = StderrCapture::new(10, 10);
    capture.push(b"word1 word2middle word3 word4");
    let message = describe_stderr(&capture).expect("there is something on both ends");
    assert!(!message.contains("word2"), "{message}");
    assert!(!message.contains("word3"), "{message}");
    assert!(message.contains("word1"), "{message}");
    assert!(message.contains("word4"), "{message}");
}

#[test]
fn a_secret_in_stderr_never_reaches_the_message() {
    let diagnostics = ChildDiagnostics {
        stderr: capture_of(b"rejected sk-abcdefghijklmnopqrstuvw\x78\n", 128, 128),
        ..ChildDiagnostics::default()
    };
    let message = describe_stdio_failure("base", &diagnostics);
    assert!(!message.contains("abcdefghijklmnopqrstuvwx"), "{message}");
    assert!(message.contains("[redacted]"), "{message}");
}

#[test]
fn an_escape_sequence_in_stderr_is_printed_rather_than_obeyed() {
    let diagnostics = ChildDiagnostics {
        stderr: capture_of(b"boom\x1b[2Jgone\n", 128, 128),
        ..ChildDiagnostics::default()
    };
    let message = describe_stdio_failure("base", &diagnostics);
    assert!(!message.contains('\u{1b}'), "{message}");
    assert!(message.contains("boom"), "{message}");
}

#[test]
fn invalid_utf8_at_a_capture_boundary_still_produces_valid_utf8() {
    let mut bytes = vec![b'a'; 7];
    bytes.extend_from_slice(&[0xE2, 0x98]); // an incomplete three-byte sequence
    let diagnostics = ChildDiagnostics {
        stderr: capture_of(&bytes, 9, 9),
        ..ChildDiagnostics::default()
    };
    let message = describe_stdio_failure("base", &diagnostics);
    assert!(std::str::from_utf8(message.as_bytes()).is_ok());
}

#[test]
fn a_long_stderr_excerpt_is_bounded() {
    let diagnostics = ChildDiagnostics {
        stderr: capture_of(&[b'x'; 10_000], 1024, 3072),
        ..ChildDiagnostics::default()
    };
    let message = describe_stdio_failure("base", &diagnostics);
    assert!(message.len() <= STDERR_DISPLAY_BYTES + "base; standard error: ".len() + 16);
}

#[test]
fn rejected_output_names_whether_it_was_cut() {
    let kept = RejectedOutput::new("hello world");
    assert_eq!(describe_rejected_output(&kept), "rejected output: hello world");

    let long = "y".repeat(REJECTED_OUTPUT_DISPLAY_BYTES * 4);
    let cut = RejectedOutput::new(&long);
    assert!(describe_rejected_output(&cut).starts_with("rejected output (truncated): "));
}

#[test]
fn rejected_output_masks_secrets_too() {
    let rejected = RejectedOutput::new("token sk-abcdefghijklmnopqrstuvw\x78 printed to stdout");
    let message = describe_rejected_output(&rejected);
    assert!(!message.contains("abcdefghijklmnopqrstuvwx"), "{message}");
}
