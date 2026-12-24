use super::{
    ChildTerm, CommandResultSnapshot, CommandStatus, SpilledCommandResultSnapshot, StreamPreviewSnapshot,
    command_status_from_term, format_command_result, format_output_with_status, format_spilled_command_result,
};
use crate::stream_preview::StreamPreview;

fn preview(max_bytes: usize, bytes: &[u8]) -> StreamPreviewSnapshot {
    let mut preview = StreamPreview::new(max_bytes);
    preview.append(bytes);
    preview.finish()
}

fn spilled(truncated: bool) -> SpilledCommandResultSnapshot {
    SpilledCommandResultSnapshot {
        command: "cat big".to_owned(),
        cwd: "/work".to_owned(),
        status: CommandStatus::ExitCode(0),
        duration_ms: Some(12),
        stdout_bytes: 20,
        stderr_bytes: 0,
        truncated,
        output_file: "/tmp/trogonai-command-1.log".to_owned(),
        stdout_file: Some("/tmp/trogonai-command-1.stdout.log".to_owned()),
        stderr_file: None,
        stdout_preview: preview(8, b"HEAD0123456789abTAIL"),
        stderr_preview: StreamPreviewSnapshot::default(),
        cancelled: false,
    }
}

#[test]
fn a_run_too_loud_to_repeat_is_reported_by_its_ends_and_where_the_rest_is() {
    let result = format_spilled_command_result(&spilled(true));

    assert_eq!(
        result.output,
        concat!(
            "exit_code=0\n",
            "truncated=true\n",
            "stdout_bytes=20\n",
            "stderr_bytes=0\n",
            "output_file=/tmp/trogonai-command-1.log\n",
            "stdout_file=/tmp/trogonai-command-1.stdout.log\n",
            "<stdout>\nHEAD\n[... 12 bytes truncated ...]\nTAIL\n</stdout>\n",
        )
    );
}

#[test]
fn a_run_that_lost_nothing_is_not_told_it_did() {
    let result = format_spilled_command_result(&spilled(false));

    assert!(result.output.contains("truncated=false\n"));
    assert!(!result.output.contains("bytes truncated"));
    assert!(!result.output.contains("<stdout>"));
}

#[test]
fn the_stored_record_names_the_files_the_model_was_pointed_at() {
    let result = format_spilled_command_result(&spilled(true));
    let record = result.command_result.expect("a spilled run stores a command record");

    assert_eq!(record.output_file.as_deref(), Some("/tmp/trogonai-command-1.log"));
    assert_eq!(
        record.stdout_file.as_deref(),
        Some("/tmp/trogonai-command-1.stdout.log")
    );
    assert_eq!(record.stderr_file, None);
    assert!(record.truncated);
    assert_eq!(record.exit_code, Some(0));
    assert_eq!(record.stdout_bytes, 20);
}

fn snapshot(status: CommandStatus) -> CommandResultSnapshot {
    CommandResultSnapshot {
        command: "printf hello".to_owned(),
        cwd: "/tmp".to_owned(),
        status,
        stdout_display: " hello\n".to_owned(),
        stderr_display: " warn\n".to_owned(),
        stdout_bytes: 7,
        stderr_bytes: 6,
        output_incomplete: false,
        duration_ms: Some(12),
    }
}

#[test]
fn nonterminal_child_terms_remain_indeterminate() {
    assert_eq!(
        command_status_from_term(ChildTerm::Indeterminate),
        CommandStatus::Indeterminate
    );
}

#[test]
fn format_output_with_status_honours_incomplete_output() {
    let result = format_output_with_status(
        "printf hi",
        "/tmp",
        CommandStatus::ExitCode(0),
        "hi\n",
        "",
        Some(5),
        true,
    );
    let record = result.command_result.expect("a completed run stores a record");
    assert!(record.output_incomplete);
    assert!(result.output.contains("<stdout>\nhi\n</stdout>"));
}

#[test]
fn foreground_result_preserves_envelopes_metadata_and_json() {
    let result = format_command_result(&snapshot(CommandStatus::ExitCode(7)));

    assert_eq!(
        result.output,
        "exit_code=7\n<stdout>\nhello\n</stdout>\n<stderr>\nwarn\n</stderr>\n"
    );

    let record = result.command_result.expect("a completed run has a record");
    assert_eq!(record.command, "printf hello");
    assert_eq!(record.cwd, "/tmp");
    assert_eq!(record.exit_code, Some(7));
    assert_eq!(record.signal, None);
    assert_eq!(record.duration_ms, Some(12));
    assert_eq!(record.stdout_bytes, 7);
    assert_eq!(record.stderr_bytes, 6);

    assert_eq!(
        record.to_json(),
        concat!(
            r#"{"kind":"command","command":"printf hello","cwd":"/tmp","exit_code":7,"#,
            r#""signal":null,"timed_out":false,"duration_ms":12,"stdout_bytes":7,"#,
            r#""stderr_bytes":6,"truncated":false,"output_file":null,"stdout_file":null,"#,
            r#""stderr_file":null}"#
        )
    );
}

#[test]
fn foreground_result_preserves_empty_finished_output() {
    let mut empty = snapshot(CommandStatus::Finished);
    empty.command = "cmd".to_owned();
    empty.stdout_display = String::new();
    empty.stderr_display = String::new();
    empty.stdout_bytes = 0;
    empty.stderr_bytes = 0;
    empty.duration_ms = None;

    assert_eq!(format_command_result(&empty).output, "process finished\n(no output)\n");
}

#[test]
fn a_signalled_run_reports_the_signal_and_no_status() {
    let result = format_command_result(&snapshot(CommandStatus::Signal(9)));

    assert_eq!(
        result.output,
        "signal=9\n<stdout>\nhello\n</stdout>\n<stderr>\nwarn\n</stderr>\n"
    );
    let record = result.command_result.expect("a completed run has a record");
    assert_eq!(record.exit_code, None);
    assert_eq!(record.signal, Some(9));
}

#[test]
fn indeterminate_status_warns_against_retrying_and_sets_the_record_flag() {
    let result = format_command_result(&snapshot(CommandStatus::Indeterminate));

    assert!(result.output.contains("termination_indeterminate=true"));
    assert!(result.output.contains("do not retry unchanged"));
    let record = result.command_result.expect("an uncertain run has a record");
    assert!(record.termination_indeterminate);
    assert_eq!(record.exit_code, None);
    assert_eq!(record.signal, None);
}

#[test]
fn command_json_omits_false_conditional_flags_in_zig_field_order() {
    let record = format_command_result(&snapshot(CommandStatus::ExitCode(7)))
        .command_result
        .expect("a completed run has a record");

    assert_eq!(
        record.to_json(),
        concat!(
            r#"{"kind":"command","command":"printf hello","cwd":"/tmp","exit_code":7,"#,
            r#""signal":null,"timed_out":false,"duration_ms":12,"stdout_bytes":7,"#,
            r#""stderr_bytes":6,"truncated":false,"output_file":null,"stdout_file":null,"#,
            r#""stderr_file":null}"#
        )
    );
}

#[test]
fn command_json_includes_true_conditional_flags_in_zig_field_order() {
    let mut command = snapshot(CommandStatus::Indeterminate);
    command.output_incomplete = true;
    let record = format_command_result(&command)
        .command_result
        .expect("an uncertain run has a record");

    assert_eq!(
        record.to_json(),
        concat!(
            r#"{"kind":"command","command":"printf hello","cwd":"/tmp","exit_code":null,"#,
            r#""signal":null,"timed_out":false,"termination_indeterminate":true,"#,
            r#""output_incomplete":true,"duration_ms":12,"stdout_bytes":7,"#,
            r#""stderr_bytes":6,"truncated":false,"output_file":null,"stdout_file":null,"#,
            r#""stderr_file":null}"#
        )
    );
}
