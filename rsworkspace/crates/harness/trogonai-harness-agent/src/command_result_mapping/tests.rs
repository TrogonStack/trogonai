use super::*;
use crate::tool_contracts::ToolExecutionStatus;

#[test]
fn non_zero_command_preserves_stderr_and_record() {
    let mut command = CommandResult::new("printf bad >&2; exit 7", "/tmp");
    command.exit_code = Some(7);
    let result = RunCommandResult {
        command_result: Some(command),
        ..RunCommandResult::new("<stderr>\nbad\n</stderr>")
    };

    let failure = Command::non_zero_failure(&result).expect("a non-zero exit is a failure");
    assert!(failure.model_output.contains(r#""stderr":"bad""#));
    assert!(failure.model_output.contains("Command exited with non-zero status"));
    assert!(
        failure
            .command_result_json
            .expect("the record is preserved")
            .contains(r#""exit_code":7"#)
    );
}

#[test]
fn indeterminate_command_is_structured_and_recoverable() {
    let mut command = CommandResult::new("printf effect > marker", "/tmp");
    command.termination_indeterminate = true;
    let result = RunCommandResult {
        command_result: Some(command),
        ..RunCommandResult::new("termination_indeterminate=true\n")
    };

    let failure = Command::non_zero_failure(&result).expect("indeterminate is a failure");
    assert_eq!(failure.status, ToolExecutionStatus::Failure);
    assert!(failure.model_output.contains("could not be confirmed"));
    assert!(failure.model_output.contains("Do not retry"));
    assert!(
        failure
            .command_result_json
            .expect("record preserved")
            .contains(r#""termination_indeterminate":true"#)
    );
}

#[test]
fn cancelled_command_mapping_preserves_cancelled_output() {
    let mut command = CommandResult::new("sleep 5", "/tmp");
    command.exit_code = Some(0);
    let result = RunCommandResult {
        cancelled: true,
        command_result: Some(command),
        ..RunCommandResult::new("ignored")
    };

    let failure = Command::cancelled_failure(&result).expect("cancelled");
    assert!(failure.cancelled);
    assert_eq!(failure.status, ToolExecutionStatus::Failure);
    assert_eq!(failure.model_output, "command cancelled\n");
}

#[test]
fn timeout_failure_preserves_cleanup_and_process_presentation() {
    let failure = Command::timeout_failure("sleep 5", "/tmp/workspace", Some(Duration::from_millis(5)), None);
    assert_eq!(
        failure.model_output,
        "timeout=true\n\
timeout_ms=5\n\
cleanup_scope=process_group_and_tracked_descendants\n\
cleanup_guarantee=best_effort\n\
message=command timed out; cleanup was attempted for the process group and tracked \
descendants, but fully detached descendants may remain\n"
    );
    assert!(
        failure
            .command_result_json
            .expect("record")
            .contains(r#""timed_out":true"#)
    );
    assert_eq!(
        failure.tool_result_memory.expect("memory").command_process(),
        Some(CommandProcessOutcome::TimedOut)
    );
}

#[test]
fn output_capture_failure_is_structured_and_recoverable() {
    let failure = Command::output_capture_failure();
    assert_eq!(failure.status, ToolExecutionStatus::Failure);
    assert!(failure.model_output.contains(r#""output_capture_failed":true"#));
    assert!(failure.model_output.contains("Command output could not be retained"));
    assert_eq!(
        failure.tool_result_memory.expect("memory").command_process(),
        Some(CommandProcessOutcome::OutputCaptureFailed)
    );
}
