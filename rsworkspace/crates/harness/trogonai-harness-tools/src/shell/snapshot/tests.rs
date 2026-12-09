use OutputCoverage::{Partial, Whole};

use serde_json::Value;

use super::*;

fn snapshot(state: SnapshotState, output_delta: Vec<u8>) -> Snapshot {
    Snapshot {
        execution_id: "shell-r".to_owned(),
        command: "cmd".to_owned(),
        cwd: "/tmp".to_owned(),
        retained: true,
        state,
        backend: Backend::Captured,
        persistence: Persistence::Session,
        output_delta,
        output_truncated: false,
        output_incomplete: false,
        duration_ms: None,
        output_file: None,
        output_framed_bytes: 0,
        stdout_bytes: 0,
        stderr_bytes: 0,
        error_name: None,
    }
}

#[test]
fn stop_fails_closed_only_for_lost_or_indeterminate_outcomes() {
    assert!(stop_result_failed(SnapshotState::Lost));
    assert!(stop_result_failed(SnapshotState::Stopped(Some(
        CommandStatus::Indeterminate
    ))));
    assert!(!stop_result_failed(SnapshotState::Stopped(Some(
        CommandStatus::Signal(9)
    ))));
    assert!(!stop_result_failed(SnapshotState::Completed(CommandStatus::ExitCode(
        0
    ))));
}

#[test]
fn lost_shell_snapshot_preserves_indeterminate_execution_guidance() {
    let body = format_snapshot(&snapshot(SnapshotState::Lost, Vec::new()), None).expect("a lost snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    assert!(object["termination_indeterminate"].as_bool().unwrap_or(false));
    let guidance = object["retry_guidance"].as_str().expect("guidance");
    assert!(guidance.contains("do not blindly rerun"));
}

#[test]
fn completed_shell_snapshot_reports_incomplete_output_without_losing_status() {
    let mut observed = snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(0)),
        b"partial output".to_vec(),
    );
    observed.output_incomplete = true;
    observed.retained = false;
    let body = format_snapshot(&observed, None).expect("an incomplete snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    assert_eq!(object["state"], "completed");
    assert_eq!(object["exit_code"], 0);
    assert!(object["output_incomplete"].as_bool().unwrap_or(false));
    let guidance = object["retry_guidance"].as_str().expect("guidance");
    assert!(guidance.contains("do not blindly rerun"));
}

#[test]
fn completed_shell_snapshot_with_shell_parse_error_carries_rewrite_guidance() {
    let mut observed = snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(1)),
        b"zsh:1: unmatched '\n".to_vec(),
    );
    observed.stderr_bytes = observed.output_delta.len();
    let body = format_snapshot(&observed, None).expect("a parse-error snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    assert_eq!(object["state"], "completed");
    assert_eq!(object["exit_code"], 1);
    assert_eq!(object["retry_guidance"].as_str(), Some(ZSH_PARSE_RETRY_GUIDANCE));
}

#[test]
fn completed_zsh_parse_error_after_earlier_delivered_output_carries_no_guidance() {
    let mut observed = snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(1)),
        b"(eval):1: unmatched \"\n".to_vec(),
    );
    observed.stdout_bytes = b"built\n".len();
    observed.stderr_bytes = observed.output_delta.len();
    let body = format_snapshot(&observed, None).expect("a later parse-error snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    assert!(parsed["retry_guidance"].is_null());
}

#[test]
fn completed_shell_snapshot_with_usage_error_carries_argument_guidance() {
    let body = format_snapshot(
            &snapshot(
                SnapshotState::Completed(CommandStatus::ExitCode(2)),
                b"usage: grep [-abcdDEFGHhIiJLlMmnOopqRSsUVvwXxZz] [-A num] [-B num]\n\t[-e pattern] [-f file] [--binary-files=value]\n".to_vec(),
            ),
            None,
        )
        .expect("a usage-error snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(parsed["exit_code"], 2);
    assert_eq!(parsed["retry_guidance"].as_str(), Some(USAGE_ERROR_RETRY_GUIDANCE));
}

#[test]
fn completed_shell_snapshot_with_ordinary_failure_has_no_retry_guidance() {
    let body = format_snapshot(
        &snapshot(
            SnapshotState::Completed(CommandStatus::ExitCode(2)),
            b"grep: /nonexistent: No such file or directory\n".to_vec(),
        ),
        None,
    )
    .expect("an ordinary failure formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    assert!(parsed["retry_guidance"].is_null());
}

#[test]
fn failure_guidance_detects_signatures_in_raw_output_when_emitted_text_is_encoded() {
    let body = format_snapshot(
        &snapshot(
            SnapshotState::Completed(CommandStatus::ExitCode(2)),
            b"usage: grep [-abcdDEFGHhIiJLlMmnOopqRSsUVvwXxZz]\npartial \x00 binary\n".to_vec(),
        ),
        None,
    )
    .expect("an encoded usage snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(parsed["retry_guidance"].as_str(), Some(USAGE_ERROR_RETRY_GUIDANCE));
}

#[test]
fn incomplete_output_guidance_takes_precedence_over_failure_guidance() {
    let mut observed = snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(2)),
        b"usage: grep [-abcdDEFGHhIiJLlMmnOopqRSsUVvwXxZz]\n".to_vec(),
    );
    observed.output_incomplete = true;
    let body = format_snapshot(&observed, None).expect("an incomplete snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let guidance = parsed["retry_guidance"].as_str().expect("guidance");
    assert!(guidance.contains("do not blindly rerun"));
}

#[test]
fn failure_guidance_detectors_match_only_their_signatures() {
    let guidance = |code: i64, output: &[u8]| failure_retry_guidance(Some(code), output, Whole);
    let none = |code: i64, output: &[u8]| assert_eq!(guidance(code, output), None, "{output:?}");

    assert_eq!(guidance(1, b"zsh:1: unmatched '\n"), Some(ZSH_PARSE_RETRY_GUIDANCE));
    assert_eq!(
        guidance(2, b"/bin/bash: -c: line 1: syntax error: unexpected end of file\n"),
        Some(LINE_SHELL_PARSE_RETRY_GUIDANCE)
    );
    assert_eq!(
        guidance(2, b"bash: -c: line 1: syntax error near unexpected token `)'\n"),
        Some(LINE_SHELL_PARSE_RETRY_GUIDANCE)
    );
    assert_eq!(
        guidance(2, b"/bin/dash: 1: Syntax error: Unterminated quoted string\n"),
        Some(LINE_SHELL_PARSE_RETRY_GUIDANCE)
    );
    assert_eq!(
        guidance(1, b"zsh: parse error near '\\n'\n"),
        Some(ZSH_PARSE_RETRY_GUIDANCE)
    );
    assert_eq!(guidance(1, b"(eval):1: unmatched \"\n"), Some(ZSH_PARSE_RETRY_GUIDANCE));
    assert_eq!(
        guidance(1, b"(eval):1: parse error near `)'\r\n"),
        Some(ZSH_PARSE_RETRY_GUIDANCE)
    );
    assert_eq!(
            guidance(
                1,
                b"/dev/fd/0: eval: line 2: unexpected EOF while looking for matching `\"'\n/dev/fd/0: eval: line 3: syntax error: unexpected end of file\n"
            ),
            Some(LINE_SHELL_PARSE_RETRY_GUIDANCE)
        );
    assert_eq!(
        guidance(
            1,
            b"/dev/fd/0: eval: line 40: unexpected EOF while looking for matching `\"'\n"
        ),
        Some(LINE_SHELL_PARSE_RETRY_GUIDANCE)
    );
    assert_eq!(
        guidance(
            1,
            b"/bin/bash: -c: line 1: unexpected EOF while looking for matching `\"'\n"
        ),
        Some(LINE_SHELL_PARSE_RETRY_GUIDANCE)
    );
    assert_eq!(
        guidance(2, b"usage: grep [-abcdDEFGHhIiJLlMmnOopqRSsUVvwXxZz]\n"),
        Some(USAGE_ERROR_RETRY_GUIDANCE)
    );
    assert_eq!(
        guidance(64, b"Usage: ls [-ABCFGHabcdfghiklmnopqrstuvwx1] [file ...]\n"),
        Some(USAGE_ERROR_RETRY_GUIDANCE)
    );
    assert_eq!(
        guidance(
            2,
            b"grep: unknown option\nusage: grep [-abcdDEFGHhIiJLlMmnOopqRSsUVvwXxZz]\n"
        ),
        Some(USAGE_ERROR_RETRY_GUIDANCE)
    );

    assert_eq!(failure_retry_guidance(Some(0), b"usage: grep\n", Whole), None);
    assert_eq!(failure_retry_guidance(None, b"zsh:1: unmatched '\n", Whole), None);
    none(1, b"main.c:4:5: error: expected ';' after expression (syntax error)\n");
    none(1, b"error: bash: syntax error\n");
    none(1, b"(eval):1: no such file or directory: missing\n");
    none(
        1,
        b"/dev/fd/0: line 3: 1 +  : syntax error: operand expected (error token is \" \")\n",
    );
    none(1, b"(eval):3: parse error: condition expected: =\n");
    none(1, b"zsh:2: parse error: condition expected: $a\n");
    none(
        1,
        b"(eval):1: unmatched \"\r\nls: /missing: No such file or directory\r\n",
    );
    none(1, b"BEFORE\nzsh:1: unmatched '\nAFTER\n");
    none(1, b"RAN\n(eval):1: unmatched \"\n");
    none(1, b"zsh:1: unmatched \"\nbye\n");
    assert_eq!(
        failure_retry_guidance(Some(1), b"(eval):1: unmatched \"\n", Partial),
        None
    );
    assert_eq!(
        failure_retry_guidance(
            Some(1),
            b"/dev/fd/0: eval: line 2: unexpected EOF while looking for matching `\"'\n",
            Partial
        ),
        Some(LINE_SHELL_PARSE_RETRY_GUIDANCE)
    );
    none(
        3,
        b"./build.sh: eval: line 4: unexpected EOF while looking for matching `\"'\n",
    );
    none(2, b"grep: /nonexistent: No such file or directory\n");
    none(1, b"");
    none(1, b"line one\nline two\nline three\nline four\nusage: not a banner\n");
}

#[test]
fn shell_snapshot_keeps_bounded_head_tail_and_control_metadata() {
    let output = format!("HEAD_SENTINEL\n{}\nTAIL_SENTINEL", "x".repeat(70 * 1024));
    let mut observed = snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(0)),
        output.into_bytes(),
    );
    observed.output_file = Some("trogonai-command-replay-large.bin".to_owned());
    let body = format_snapshot(&observed, None).expect("a large snapshot formats");
    assert!(body.len() <= LARGE_RESULT_THRESHOLD_BYTES);
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    assert_eq!(
        object["full_output_handle"].as_str(),
        Some("trogonai-command-replay-large.bin")
    );
    assert!(object["output_truncated"].as_bool().unwrap_or(false));
    let projected = object["output_delta"].as_str().expect("projected output");
    assert!(projected.contains("HEAD_SENTINEL"));
    assert!(projected.contains("TAIL_SENTINEL"));
    assert!(projected.contains("bytes omitted"));
}

#[test]
fn a_clipped_view_keeps_a_failure_from_the_middle_of_the_output() {
    let passing = |from: usize| -> String {
        (from..from + 1200)
            .map(|n| format!("test_ok_{n:04} (tests.test_suite.Case) ... ok\n"))
            .collect()
    };
    let output = format!(
        "HEAD_SENTINEL\n{}test_ledger_balance_0417 (tests.test_ledger.LedgerTest) ... FAIL\n{}\
======================================================================\n\
FAIL: test_ledger_balance_0417 (tests.test_ledger.LedgerTest)\n\
----------------------------------------------------------------------\n\
Traceback (most recent call last):\n  File \"tests/test_ledger.py\", line 9, in test\n\
AssertionError: 7731 != 7713\n\n{}Ran 2400 tests\n\nFAILED (failures=1)\n",
        passing(0),
        passing(1200),
        passing(2400),
    );
    let mut observed = snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(1)),
        output.into_bytes(),
    );
    observed.output_file = Some("trogonai-command-replay-suite.bin".to_owned());
    let body = format_snapshot(&observed, None).expect("a large snapshot formats");
    assert!(body.len() <= LARGE_RESULT_THRESHOLD_BYTES);
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let shown = parsed["output_delta"].as_str().expect("projected output");
    assert!(shown.contains("HEAD_SENTINEL"), "{shown}");
    assert!(shown.contains("FAILED (failures=1)"), "{shown}");
    assert!(
        shown.contains("test_ledger_balance_0417 (tests.test_ledger.LedgerTest) ... FAIL"),
        "{shown}"
    );
    assert!(shown.contains("AssertionError: 7731 != 7713"), "{shown}");

    // The request-time rewrite folds the passing tests the cut kept; the
    // failure lines survive it.
    let projected = crate::shell::model_snapshot_content(&body, true).expect("the view is rewritten");
    let parsed: Value = serde_json::from_str(&projected).expect("json");
    let shown = parsed["output_delta"].as_str().expect("projected output");
    assert!(shown.contains("passing tests omitted"), "{shown}");
    assert!(
        shown.contains("test_ledger_balance_0417 (tests.test_ledger.LedgerTest) ... FAIL"),
        "{shown}"
    );
    assert!(shown.contains("AssertionError: 7731 != 7713"), "{shown}");
}

#[test]
fn a_clipped_view_without_failures_is_the_head_and_tail() {
    let output = format!("HEAD_SENTINEL\n{}\nTAIL_SENTINEL", "x\n".repeat(35 * 1024));
    let bytes = output.as_bytes();
    let failures = failure_windows(bytes);
    assert!(failures.is_empty());
    assert_eq!(
        excerpt_raw(bytes, &failures, 4096, OMISSION_MARKER),
        head_tail_raw(bytes, 4096, OMISSION_MARKER)
    );
}

#[test]
fn failure_lines_stay_within_the_room_they_are_given() {
    let output = "ok\nERROR one\nok\nok\nok\nok\nok\nERROR two\nok\n".repeat(400);
    let bytes = output.as_bytes();
    let failures = failure_windows(bytes);
    assert_eq!(&bytes[failures[0].clone()], b"ok\nERROR one\nok\nok");
    let excerpt = excerpt_raw(bytes, &failures, 3000, OMISSION_MARKER);
    assert_eq!(excerpt.len(), 3000);
    assert!(excerpt.windows(5).any(|window| window == b"ERROR"));
}

#[test]
fn a_clipped_view_points_at_saved_output_only_when_there_is_some() {
    let output = format!("HEAD_SENTINEL\n{}\nTAIL_SENTINEL", "x".repeat(70 * 1024));
    let mut observed = snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(0)),
        output.into_bytes(),
    );
    let view = |observed: &Snapshot| {
        let body = format_snapshot(observed, None).expect("a large snapshot formats");
        let parsed: Value = serde_json::from_str(&body).expect("json");
        parsed["output_delta"].as_str().expect("projected output").to_owned()
    };

    let unsaved = view(&observed);
    assert!(unsaved.contains(UNSAVED_OMISSION_MARKER), "{unsaved}");
    assert!(!unsaved.contains("full_output_handle"), "{unsaved}");
    assert!(unsaved.contains("TAIL_SENTINEL"), "{unsaved}");

    observed.output_file = Some("command-replay-large.bin".to_owned());
    let saved = view(&observed);
    assert!(saved.contains(OMISSION_MARKER), "{saved}");
    assert!(saved.contains("TAIL_SENTINEL"), "{saved}");
}

#[test]
fn shell_snapshot_projects_hostile_bytes_as_readable_terminal_safe_text() {
    let raw = b"\x1b[31mRED\x1b[0m\rREWRITE\t\x00\xff\nCONTROL_TAIL\n";
    let mut observed = snapshot(SnapshotState::Completed(CommandStatus::ExitCode(0)), raw.to_vec());
    observed.output_file = Some("trogonai-command-replay-hostile.bin".to_owned());
    let body = format_snapshot(&observed, None).expect("hostile output formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    let output = object["output_delta"].as_str().expect("output");
    assert!(object["output_terminal_safe"].as_bool().unwrap_or(false));
    assert_eq!(
        output, "REWRITE\\x09\\x00\\xff\\x0aCONTROL_TAIL\\x0a",
        "the color codes are removed, the redrawn line keeps its final state, \
             and the remaining controls are spelled out"
    );
    assert_eq!(
        object["full_output_handle"].as_str(),
        Some("trogonai-command-replay-hostile.bin")
    );
}

#[test]
fn colored_output_reaches_the_model_without_its_terminal_controls() {
    let raw = b"\x1b[1m\x1b[32m   Compiling\x1b[0m demo v0.1.0\r\n\
            \x1b[1m\x1b[36m    Building\x1b[0m [=>  ] 1/2\r\x1b[K\
            \x1b[1m\x1b[32m    Finished\x1b[0m `test` profile\r\n";
    let mut observed = snapshot(SnapshotState::Completed(CommandStatus::ExitCode(0)), raw.to_vec());
    observed.output_file = Some("trogonai-command-replay-colored.bin".to_owned());
    let body = format_snapshot(&observed, None).expect("colored output formats");
    assert!(!body.contains("\\u001b"), "{body}");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    assert_eq!(
        object["output_delta"].as_str(),
        Some("   Compiling demo v0.1.0\n    Finished `test` profile\n")
    );
    assert_eq!(
        object["full_output_handle"].as_str(),
        Some("trogonai-command-replay-colored.bin"),
        "the exact bytes stay behind the handle"
    );
    assert_eq!(observed.output_delta, raw, "only the model view changes");
}

#[test]
fn shell_snapshot_keeps_a_hostile_output_tail_within_the_result_limit() {
    let raw = [vec![0xff; 70 * 1024], b"\nCONTROL_TAIL".to_vec()].concat();
    let mut observed = snapshot(SnapshotState::Completed(CommandStatus::ExitCode(0)), raw);
    observed.output_file = Some("trogonai-command-replay-hostile-large.bin".to_owned());
    let body = format_snapshot(&observed, None).expect("hostile large output formats");
    assert!(body.len() <= LARGE_RESULT_THRESHOLD_BYTES);
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    let output = object["output_delta"].as_str().expect("output");
    assert!(output.contains("\\xff"));
    assert!(output.contains("bytes omitted"));
    assert!(output.contains("CONTROL_TAIL"));
    assert!(object["output_truncated"].as_bool().unwrap_or(false));
}

#[test]
fn running_shell_snapshot_leaves_continuation_intent_to_the_caller() {
    let body =
        format_snapshot(&snapshot(SnapshotState::Running, Vec::new()), None).expect("a running snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let object = parsed.as_object().expect("an object");
    assert!(object.get("next_action").is_none());
    assert_eq!(object["session_id"], "shell-r");
    assert_eq!(object["state"], "running");
}

#[test]
fn a_running_result_says_the_command_is_still_running_and_how_to_wait_for_it() {
    let body =
        format_snapshot(&snapshot(SnapshotState::Running, Vec::new()), None).expect("a running snapshot formats");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(
        parsed["note"],
        r#"The command is still running in the background. To wait for it, call shell with {"action":"interact","session_id":"shell-r","yield_time_ms":300000}; do not run it again."#
    );
}

#[test]
fn only_a_running_command_with_a_session_to_wait_on_gets_a_note() {
    let ended = format_snapshot(
        &snapshot(SnapshotState::Completed(CommandStatus::ExitCode(0)), Vec::new()),
        None,
    )
    .expect("an ended snapshot formats");
    assert!(!ended.contains("\"note\""), "{ended}");
    let mut unretained = snapshot(SnapshotState::Running, Vec::new());
    unretained.retained = false;
    let body = format_snapshot(&unretained, None).expect("a running snapshot formats");
    assert!(!body.contains("\"note\""), "{body}");
}
