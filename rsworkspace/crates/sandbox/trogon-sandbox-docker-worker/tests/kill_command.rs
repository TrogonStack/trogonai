//! Kill-command (Unix signal delivery to a detached exec) integration tests.
//!
//! ```text
//! cargo test -p trogon-sandbox-docker-worker kill_command
//! ```

mod docker_support;

use docker_support::{
    TestResult, build_provider, count_processes, fresh_lease_id, lease_request, wait_completed, wait_for_process_count,
};
use trogon_sandbox_protocol::Provider as _;

use std::time::Duration;

use trogon_sandbox_contract::{
    BootMode, CommandDeadline, CommandEnv, ExecutionId, KillCommandResponse, LeaseId, LeaseRequest, OutputRetention,
    PollCommandResponse, StdinMode, StreamedOutput, UnixSignal,
};

/// How long a test waits for a process state it asserts (an exec started, a killed tree gone). Rootless Podman takes
/// about half a second to start an exec and more when the box is busy; the wait ends as soon as the state appears.
const PROCESS_STATE_LIMIT: Duration = Duration::from_secs(30);

fn bare_lease_request() -> TestResult<LeaseRequest> {
    lease_request("kill-command-test", BootMode::Bare)
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_command_signals_running_process_and_it_completes() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let execution_id = provider
        .run_command_for_lease_detached(
            &lease_id,
            vec!["sleep".to_string(), "300".to_string()],
            None,
            &CommandEnv::default(),
            60,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Timeout,
            usize::MAX,
            None,
        )
        .await?;

    // Wait for the exec to actually be running before killing it: starting one takes as long as the engine takes.
    wait_for_process_count(&provider, &lease_id, "^sleep 300 *$", 1, PROCESS_STATE_LIMIT).await?;

    let first_poll = provider
        .poll_command_for_lease(&lease_id, &execution_id)
        .await
        .ok_or("the execution is tracked")?;
    assert!(
        matches!(first_poll, PollCommandResponse::Running),
        "expected Running before kill_command, got {first_poll:?}"
    );

    let kill_response = provider
        .kill_command_for_lease(&lease_id, &execution_id, UnixSignal::Kill)
        .await;
    assert!(
        matches!(kill_response, KillCommandResponse::Signaled),
        "expected Signaled, got {kill_response:?}"
    );

    let completed = wait_completed(&provider, &lease_id, &execution_id, 10).await?;

    assert_ne!(
        completed.exit_code, 0,
        "expected a non-zero exit code after SIGKILL, got {completed:?}"
    );

    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_command_returns_already_completed_for_finished_execution() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let execution_id = provider
        .run_command_for_lease_detached(
            &lease_id,
            vec!["true".to_string()],
            None,
            &CommandEnv::default(),
            30,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Timeout,
            usize::MAX,
            None,
        )
        .await?;

    let _completed = wait_completed(&provider, &lease_id, &execution_id, 10).await?;

    let kill_response = provider
        .kill_command_for_lease(&lease_id, &execution_id, UnixSignal::Term)
        .await;
    assert!(
        matches!(kill_response, KillCommandResponse::AlreadyCompleted),
        "expected AlreadyCompleted, got {kill_response:?}"
    );

    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_command_returns_not_found_for_unknown_execution_id() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let lease_id = LeaseId::new("no-such-lease");
    let result = provider
        .kill_command_for_lease(&lease_id, &ExecutionId::new("no-such-execution-id"), UnixSignal::Term)
        .await;
    assert!(matches!(result, KillCommandResponse::NotFound));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_command_also_kills_child_processes() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let execution_id = provider
        .run_command_for_lease_detached(
            &lease_id,
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "sleep 301 & sleep 302 & wait".to_string(),
            ],
            None,
            &CommandEnv::default(),
            60,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Timeout,
            usize::MAX,
            None,
        )
        .await?;

    wait_for_process_count(&provider, &lease_id, "^sleep 30[12] *$", 2, PROCESS_STATE_LIMIT).await?;

    let kill_response = provider
        .kill_command_for_lease(&lease_id, &execution_id, UnixSignal::Kill)
        .await;
    assert!(
        matches!(kill_response, KillCommandResponse::Signaled),
        "expected Signaled, got {kill_response:?}"
    );

    wait_completed(&provider, &lease_id, &execution_id, 10).await?;

    assert_eq!(
        count_processes(&provider, &lease_id, "^sleep 30[12] *$").await?,
        0,
        "children should be killed too"
    );

    let second = provider
        .kill_command_for_lease(&lease_id, &execution_id, UnixSignal::Kill)
        .await;
    assert!(
        matches!(second, KillCommandResponse::AlreadyCompleted),
        "expected AlreadyCompleted, got {second:?}"
    );

    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn lease_deadline_command_outlives_timeout_seconds_until_killed() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let execution_id = provider
        .run_command_for_lease_detached(
            &lease_id,
            vec!["sleep".to_string(), "300".to_string()],
            None,
            &CommandEnv::default(),
            2,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Lease,
            usize::MAX,
            None,
        )
        .await?;

    tokio::time::sleep(Duration::from_secs(4)).await;

    let poll = provider
        .poll_command_for_lease(&lease_id, &execution_id)
        .await
        .ok_or("the execution is tracked")?;
    assert!(
        matches!(poll, PollCommandResponse::Running),
        "lease deadline command must outlive timeout_seconds, got {poll:?}"
    );

    let kill_response = provider
        .kill_command_for_lease(&lease_id, &execution_id, UnixSignal::Kill)
        .await;
    assert!(
        matches!(kill_response, KillCommandResponse::Signaled),
        "expected Signaled, got {kill_response:?}"
    );

    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn synchronous_timeout_kills_the_exec_and_reports_timed_out() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let output = provider
        .run_command_for_lease(
            &lease_id,
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "sleep 303 & sleep 304 & wait".to_string(),
            ],
            None,
            &CommandEnv::default(),
            1,
            None,
            StreamedOutput::Disabled,
            usize::MAX,
        )
        .await?;
    assert_eq!(output.exit_code, -1);
    assert!(output.timed_out.is_timed_out(), "got {output:?}");

    wait_for_process_count(&provider, &lease_id, "^sleep 30[34] *$", 0, PROCESS_STATE_LIMIT)
        .await
        .map_err(|error| format!("the timed-out exec's process tree must be killed: {error}"))?;

    provider.cancel(&lease_id).await?;
    Ok(())
}

/// A zero deadline fires on the first poll, before the exec exists. The worker must still start-then-kill the exec
/// (or never start it) and report a timeout, not "termination is unconfirmed" while the command runs on.
#[tokio::test(flavor = "multi_thread")]
async fn synchronous_deadline_before_the_exec_exists_kills_it_and_reports_timed_out() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let output = provider
        .run_command_for_lease(
            &lease_id,
            vec!["sh".to_string(), "-c".to_string(), "sleep 305 & wait".to_string()],
            None,
            &CommandEnv::default(),
            0,
            None,
            StreamedOutput::Disabled,
            usize::MAX,
        )
        .await?;
    assert_eq!(output.exit_code, -1);
    assert!(output.timed_out.is_timed_out(), "got {output:?}");

    wait_for_process_count(&provider, &lease_id, "^sleep 305 *$", 0, PROCESS_STATE_LIMIT)
        .await
        .map_err(|error| format!("the timed-out exec's process tree must be killed: {error}"))?;

    provider.cancel(&lease_id).await?;
    Ok(())
}

/// The detached path shares the timeout cleanup: a zero deadline must complete as timed out, not leave the
/// execution reporting "termination is unconfirmed".
#[tokio::test(flavor = "multi_thread")]
async fn detached_deadline_before_the_exec_exists_kills_it_and_reports_timed_out() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let execution_id = provider
        .run_command_for_lease_detached(
            &lease_id,
            vec!["sh".to_string(), "-c".to_string(), "sleep 306 & wait".to_string()],
            None,
            &CommandEnv::default(),
            0,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Timeout,
            usize::MAX,
            None,
        )
        .await?;

    let completed = wait_completed(&provider, &lease_id, &execution_id, 30).await?;
    assert_eq!(completed.exit_code, -1);
    assert!(completed.timed_out.is_timed_out(), "got {completed:?}");

    wait_for_process_count(&provider, &lease_id, "^sleep 306 *$", 0, PROCESS_STATE_LIMIT)
        .await
        .map_err(|error| format!("the timed-out exec's process tree must be killed: {error}"))?;

    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn synchronous_output_over_the_cap_is_truncated() -> TestResult {
    let provider = build_provider("kill_command").await?;

    let req = bare_lease_request()?;
    let lease_id = fresh_lease_id();
    provider.lease(&req, &lease_id).await?;

    let output = provider
        .run_command_for_lease(
            &lease_id,
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf HEAD; head -c 100000 /dev/zero | tr '\\0' x; printf TAIL".to_string(),
            ],
            None,
            &CommandEnv::default(),
            30,
            None,
            StreamedOutput::Disabled,
            1024,
        )
        .await?;
    assert_eq!(output.exit_code, 0);
    assert!(output.truncated.is_truncated());
    assert!(output.stdout.starts_with(b"HEAD"));
    assert!(output.stdout.ends_with(b"TAIL"));
    assert!(output.stdout.len() < 1024 + 64, "got {}", output.stdout.len());

    provider.cancel(&lease_id).await?;
    Ok(())
}
