use std::time::Duration;

use trogon_sandbox_contract::{
    CommandOutput, ExecutionId, LeaseError, LeaseId, LogChunk, LogsContinuation, OutputStream, OutputTruncation,
    PollCommandResponse, ReadLogsResponse, RunCommandResponse, RunCommandStartedResponse,
};

use super::{
    Polled, attached_output, await_completed, completed_output, logs_output, poll_output, polled, started_execution_id,
};
use crate::inputs::command_inputs::{PollCommandOutput, ReadLogsOutput, RunCommandOutput};
use crate::testing::{Reply, ScriptedBus, TestResult};
use crate::tool_error::ToolError;

fn output() -> CommandOutput {
    CommandOutput {
        exit_code: 3,
        stdout: b"out".to_vec(),
        stderr: b"err".to_vec(),
        ..CommandOutput::default()
    }
}

fn refusal() -> LeaseError {
    LeaseError::NoProviderAvailable
}

fn started() -> RunCommandResponse {
    RunCommandResponse::Started(RunCommandStartedResponse {
        execution_id: ExecutionId::new("e-1"),
        origin: Default::default(),
    })
}

fn completed(bytes_out: &[u8], bytes_err: &[u8]) -> CommandOutput {
    CommandOutput {
        exit_code: 3,
        stdout: bytes_out.to_vec(),
        stderr: bytes_err.to_vec(),
        ..CommandOutput::default()
    }
}

#[test]
fn a_utf8_command_returns_decoded_text_without_base64() -> TestResult {
    let RunCommandOutput::Completed { exit_code, output } = completed_output(&output()) else {
        return Err("expected a completed output".into());
    };
    assert_eq!(exit_code, 3);
    assert_eq!(output.stdout.as_deref(), Some("out"));
    assert_eq!(output.stderr.as_deref(), Some("err"));
    assert_eq!((output.stdout_base64, output.stderr_base64), (None, None));
    Ok(())
}

#[test]
fn text_is_decoded_exactly_including_multibyte_characters_and_empty_streams() -> TestResult {
    let RunCommandOutput::Completed { output, .. } = completed_output(&completed("héllo ✓\n".as_bytes(), b""))
    else {
        return Err("expected a completed output".into());
    };
    assert_eq!(output.stdout.as_deref(), Some("héllo ✓\n"));
    assert_eq!(output.stderr.as_deref(), Some(""));
    Ok(())
}

#[test]
fn a_stream_that_is_not_utf8_keeps_its_exact_bytes_as_base64() -> TestResult {
    // 0xFF 0xFE can never start a UTF-8 sequence; the clean stderr is unaffected.
    let RunCommandOutput::Completed { output, .. } = completed_output(&completed(&[b'a', 0xFF, 0xFE, b'b'], b"fine"))
    else {
        return Err("expected a completed output".into());
    };
    assert_eq!(output.stdout, None);
    assert_eq!(output.stdout_base64.as_deref(), Some("Yf/+Yg=="));
    assert_eq!(output.stderr.as_deref(), Some("fine"));
    assert_eq!(output.stderr_base64, None);
    Ok(())
}

#[test]
fn a_multibyte_character_cut_in_half_is_not_utf8() -> TestResult {
    let truncated = &"✓".as_bytes()[..2];
    let RunCommandOutput::Completed { output, .. } = completed_output(&completed(b"", truncated)) else {
        return Err("expected a completed output".into());
    };
    assert_eq!((output.stderr.as_deref(), output.stderr_base64.is_some()), (None, true));
    Ok(())
}

#[test]
fn the_json_carries_one_field_per_stream() -> TestResult {
    let json = serde_json::to_value(completed_output(&completed(b"ok\n", &[0xC3])))?;
    assert_eq!(
        json,
        serde_json::json!({"outcome": "completed", "exit_code": 3, "stdout": "ok\n", "stderr_base64": "ww=="})
    );
    Ok(())
}

#[test]
fn a_foreground_launch_returns_its_output_or_an_error() {
    assert!(matches!(attached_output(RunCommandResponse::Completed(output())), Ok(o) if o.exit_code == 3));
    assert!(matches!(attached_output(started()), Err(ToolError::UnexpectedReply(_))));
    assert!(matches!(
        attached_output(RunCommandResponse::Denied(refusal())),
        Err(ToolError::Client(_))
    ));
}

#[test]
fn a_detached_launch_returns_its_execution_id_or_an_error() {
    assert!(matches!(started_execution_id(started()), Ok(id) if id.as_str() == "e-1"));
    assert!(matches!(
        started_execution_id(RunCommandResponse::Completed(output())),
        Err(ToolError::UnexpectedReply(_))
    ));
    assert!(matches!(
        started_execution_id(RunCommandResponse::Denied(refusal())),
        Err(ToolError::Client(_))
    ));
}

#[test]
fn a_poll_maps_each_status() {
    assert!(matches!(
        poll_output(PollCommandResponse::Running),
        Ok(PollCommandOutput::Running)
    ));
    assert!(matches!(
        poll_output(PollCommandResponse::NotFound),
        Ok(PollCommandOutput::NotFound)
    ));
    assert!(matches!(
        poll_output(PollCommandResponse::Completed(output())),
        Ok(PollCommandOutput::Completed { exit_code: 3, .. })
    ));
    assert!(matches!(
        poll_output(PollCommandResponse::Denied(refusal())),
        Err(ToolError::Client(_))
    ));
    assert!(matches!(polled(PollCommandResponse::Running), Ok(Polled::Running)));
}

#[test]
fn logs_keep_their_stream_and_cursor() -> TestResult {
    let chunk = |seq, stream| LogChunk {
        log_seq: seq,
        stream,
        seq,
        data: b"x".to_vec(),
    };
    let response = ReadLogsResponse::Logs {
        chunks: vec![chunk(1, OutputStream::Stdout), chunk(2, OutputStream::Stderr)],
        next_seq: 3,
        has_more: LogsContinuation::HasMore,
        truncated: OutputTruncation::Truncated,
        exited: Default::default(),
    };
    let Ok(ReadLogsOutput::Logs {
        chunks,
        next_seq,
        has_more,
        truncated,
    }) = logs_output(response)
    else {
        return Err("expected logs".into());
    };
    let streams: Vec<&str> = chunks.iter().map(|c| c.stream.as_str()).collect();
    assert_eq!(
        (streams, next_seq, has_more, truncated),
        (vec!["stdout", "stderr"], 3, true, true)
    );
    assert!(matches!(
        logs_output(ReadLogsResponse::Unsupported),
        Ok(ReadLogsOutput::Unsupported)
    ));
    assert!(matches!(
        logs_output(ReadLogsResponse::Denied(refusal())),
        Err(ToolError::Client(_))
    ));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn waiting_returns_the_output_once_the_command_completes() -> TestResult {
    let bus = ScriptedBus::scripted(vec![
        Reply::json(&PollCommandResponse::Running)?,
        Reply::json(&PollCommandResponse::Completed(output()))?,
    ]);
    let log = bus.log();
    let client = bus.into_client();
    let done = await_completed(&client, &LeaseId::new("l-1"), &ExecutionId::new("e-1"), 5).await?;
    assert_eq!(done.exit_code, 3);
    assert_eq!(log.all().len(), 2);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn waiting_reports_a_command_the_worker_forgot() -> TestResult {
    let client = ScriptedBus::replying(&PollCommandResponse::NotFound)?.into_client();
    let result = await_completed(&client, &LeaseId::new("l-1"), &ExecutionId::new("e-1"), 5).await;
    assert!(matches!(result, Err(ToolError::ExecutionUnknown(id)) if id == "e-1"));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn waiting_gives_up_after_the_timeout_and_the_grace() -> TestResult {
    let client = ScriptedBus::replying(&PollCommandResponse::Running)?.into_client();
    let started_at = tokio::time::Instant::now();
    let result = await_completed(&client, &LeaseId::new("l-1"), &ExecutionId::new("e-1"), 1).await;
    assert!(matches!(result, Err(ToolError::ExecutionUnfinished(id)) if id == "e-1"));
    assert!(started_at.elapsed() >= Duration::from_secs(31));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn waiting_surfaces_a_broker_refusal() -> TestResult {
    let client = ScriptedBus::replying(&PollCommandResponse::Denied(refusal()))?.into_client();
    let result = await_completed(&client, &LeaseId::new("l-1"), &ExecutionId::new("e-1"), 1).await;
    assert!(matches!(result, Err(ToolError::Client(_))));
    Ok(())
}
