//! Graceful stop (SIGTERM, then SIGKILL after a grace period) and restart of
//! detached commands.
//!
//! ```text
//! cargo test -p trogon-sandbox-docker-worker stop_restart
//! ```

mod docker_support;

use docker_support::{
    TestResult, build_provider, count_processes, fresh_lease_id, lease_request, wait_for_process_count,
};

use std::time::Duration;

use trogon_sandbox_contract::{
    BootMode, CommandDeadline, CommandEnv, ExecutionId, LeaseId, LeaseRequest, ListProcessesResponse, OutputRetention,
    PollCommandResponse, ProcessName, ProcessSpec, ProcessState, ReadinessNeedle, ReadinessProbe,
    RestartCommandResponse, StdinMode, StopCommandResponse, StopSignal, StreamedOutput, WaitReadyResponse,
};
use trogon_sandbox_docker_worker::adapter::DockerWorkerProvider;
use trogon_sandbox_protocol::Provider;

const SLEEP_300: &str = "^sleep 300 *$";

/// How long a readiness wait may take to report `Ready` or `Failed`. The wait's clock starts before the engine has
/// created the process: on a loaded rootless Podman engine, creating an exec alone took up to 12 s and an exec's
/// first output arrived up to 44 s after creation (#3123), so a 10 s wait could end before the process existed. A
/// passing wait returns as soon as the probe passes.
const READY_LIMIT: Duration = Duration::from_secs(60);

async fn start(
    provider: &DockerWorkerProvider,
    lease_id: &LeaseId,
    script: &str,
    process: Option<ProcessSpec>,
) -> TestResult<ExecutionId> {
    Ok(provider
        .run_command_for_lease_detached(
            lease_id,
            vec!["sh".to_string(), "-c".to_string(), script.to_string()],
            None,
            &CommandEnv::default(),
            120,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Timeout,
            usize::MAX,
            process,
        )
        .await?)
}

async fn leased(provider: &DockerWorkerProvider) -> TestResult<LeaseId> {
    let lease_id = fresh_lease_id();
    provider.lease(&bare_lease_request()?, &lease_id).await?;
    Ok(lease_id)
}

/// Reports the process ready once its output contains `needle`.
fn ready_on(needle: &str) -> TestResult<ProcessSpec> {
    Ok(ProcessSpec {
        name: None,
        readiness: Some(ReadinessProbe::OutputContains {
            needle: ReadinessNeedle::new(needle)?,
        }),
    })
}

fn bare_lease_request() -> TestResult<LeaseRequest> {
    lease_request("stop-restart-test", BootMode::Bare)
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_ends_a_cooperative_command_with_sigterm() -> TestResult {
    let provider = build_provider("stop_restart").await?;
    let lease_id = leased(&provider).await?;
    let execution_id = start(
        &provider,
        &lease_id,
        "echo started; sleep 300",
        Some(ready_on("started")?),
    )
    .await?;
    assert_eq!(
        provider
            .wait_ready_for_lease(&lease_id, &execution_id, READY_LIMIT)
            .await,
        WaitReadyResponse::Ready
    );

    let response = provider
        .stop_command_for_lease(&lease_id, &execution_id, Duration::from_secs(10))
        .await;
    assert_eq!(
        response,
        StopCommandResponse::Stopped {
            signal: StopSignal::Term
        }
    );
    assert!(matches!(
        provider.poll_command_for_lease(&lease_id, &execution_id).await,
        Some(PollCommandResponse::Completed(_))
    ));

    // A second stop finds it finished.
    assert_eq!(
        provider
            .stop_command_for_lease(&lease_id, &execution_id, Duration::from_secs(1))
            .await,
        StopCommandResponse::AlreadyCompleted
    );
    assert_eq!(
        provider
            .stop_command_for_lease(
                &lease_id,
                &ExecutionId::new("no-such-execution"),
                Duration::from_secs(1)
            )
            .await,
        StopCommandResponse::NotFound
    );
    provider.cancel(&lease_id).await?;
    Ok(())
}

/// A stop sent before the exec has started waits for the start instead of
/// reporting the live command as unknown and leaving it running.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_sent_right_after_start_ends_the_command() -> TestResult {
    let provider = build_provider("stop_restart").await?;
    let lease_id = leased(&provider).await?;
    let execution_id = start(&provider, &lease_id, "sleep 300", None).await?;

    let response = provider
        .stop_command_for_lease(&lease_id, &execution_id, Duration::from_secs(10))
        .await;
    assert_eq!(
        response,
        StopCommandResponse::Stopped {
            signal: StopSignal::Term
        }
    );
    assert_eq!(count_processes(&provider, &lease_id, SLEEP_300).await?, 0);
    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_ends_a_child_that_cleared_its_environment_and_leaves_an_unrelated_command_running() -> TestResult {
    let provider = build_provider("stop_restart").await?;
    let lease_id = leased(&provider).await?;
    let target = start(&provider, &lease_id, "env -i sleep 3601; true", None).await?;
    // The sleep appears in the process list only after env -i has cleared its environment.
    wait_for_process_count(&provider, &lease_id, "^sleep 3601 *$", 1).await?;
    let sentinel = start(&provider, &lease_id, "sleep 3602", None).await?;
    wait_for_process_count(&provider, &lease_id, "^sleep 3602 *$", 1).await?;

    let response = provider
        .stop_command_for_lease(&lease_id, &target, Duration::from_secs(10))
        .await;
    assert_eq!(
        response,
        StopCommandResponse::Stopped {
            signal: StopSignal::Term
        }
    );
    wait_for_process_count(&provider, &lease_id, "^sleep 3601 *$", 0).await?;
    assert_eq!(
        count_processes(&provider, &lease_id, "^sleep 3602 *$").await?,
        1,
        "the unrelated command must be left intact"
    );
    assert!(matches!(
        provider.poll_command_for_lease(&lease_id, &sentinel).await,
        Some(PollCommandResponse::Running)
    ));

    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_escalates_to_sigkill_for_a_child_with_cleared_environment_that_ignores_sigterm() -> TestResult {
    let provider = build_provider("stop_restart").await?;
    let lease_id = leased(&provider).await?;
    let execution_id = start(
        &provider,
        &lease_id,
        "env -i sh -c 'trap \"\" TERM; sleep 3605' & wait",
        None,
    )
    .await?;
    wait_for_process_count(&provider, &lease_id, "^sleep 3605 *$", 1).await?;

    let response = provider
        .stop_command_for_lease(&lease_id, &execution_id, Duration::from_secs(1))
        .await;
    assert_eq!(
        response,
        StopCommandResponse::Stopped {
            signal: StopSignal::Kill
        }
    );
    wait_for_process_count(&provider, &lease_id, "^sleep 3605 *$", 0).await?;

    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_escalates_to_sigkill_when_sigterm_is_ignored() -> TestResult {
    let provider = build_provider("stop_restart").await?;
    let lease_id = leased(&provider).await?;
    // An ignored SIGTERM disposition is inherited by the children, so only
    // SIGKILL ends this loop.
    let execution_id = start(
        &provider,
        &lease_id,
        "trap '' TERM; echo trapped; while true; do sleep 1; done",
        Some(ready_on("trapped")?),
    )
    .await?;
    assert_eq!(
        provider
            .wait_ready_for_lease(&lease_id, &execution_id, READY_LIMIT)
            .await,
        WaitReadyResponse::Ready
    );

    let started = std::time::Instant::now();
    let response = provider
        .stop_command_for_lease(&lease_id, &execution_id, Duration::from_secs(1))
        .await;
    assert_eq!(
        response,
        StopCommandResponse::Stopped {
            signal: StopSignal::Kill
        }
    );
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "SIGKILL must wait out the grace period"
    );
    provider.cancel(&lease_id).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_reruns_a_named_process_under_a_new_execution_id() -> TestResult {
    let provider = build_provider("stop_restart").await?;
    let lease_id = leased(&provider).await?;
    let spec = ProcessSpec {
        name: Some(ProcessName::new("server")?),
        ..ready_on("server-is-up")?
    };
    let first = start(&provider, &lease_id, "echo server-is-up; sleep 300", Some(spec)).await?;
    assert_eq!(
        provider.wait_ready_for_lease(&lease_id, &first, READY_LIMIT).await,
        WaitReadyResponse::Ready
    );

    let RestartCommandResponse::Restarted { execution_id: second } = provider
        .restart_command_for_lease(&lease_id, &first, Duration::from_secs(10))
        .await
    else {
        return Err("expected Restarted".into());
    };
    assert_ne!(first, second, "a restart gets a new execution id");

    // The new execution is probed again, from its own output.
    assert_eq!(
        provider.wait_ready_for_lease(&lease_id, &second, READY_LIMIT).await,
        WaitReadyResponse::Ready
    );
    let ListProcessesResponse::Processes { processes } = provider.list_processes_for_lease(&lease_id).await else {
        return Err("expected processes".into());
    };
    let running: Vec<_> = processes
        .iter()
        .filter(|p| p.name.as_ref().map(ProcessName::as_str) == Some("server") && p.state == ProcessState::Running)
        .collect();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].execution_id, second);

    // Unknown executions have nothing to restart.
    assert_eq!(
        provider
            .restart_command_for_lease(
                &lease_id,
                &ExecutionId::new("no-such-execution"),
                Duration::from_secs(1)
            )
            .await,
        RestartCommandResponse::NotFound
    );
    provider.cancel(&lease_id).await?;
    Ok(())
}
