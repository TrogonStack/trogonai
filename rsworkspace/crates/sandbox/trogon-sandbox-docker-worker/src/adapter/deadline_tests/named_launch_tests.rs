//! Concurrent named launches share one creation, and a launch that fails before starting leaves no reusable name.

use trogon_sandbox_contract::CommandLaunchOrigin;

use super::*;

async fn launch_named(
    provider: &DockerWorkerProvider,
    lease: &LeaseId,
    cwd: Option<&str>,
    process: ProcessSpec,
) -> anyhow::Result<trogon_sandbox_contract::RunCommandStartedResponse> {
    provider
        .run_command_for_lease_detached_redacting_with_origin(
            lease,
            vec!["held-command".into()],
            cwd.map(str::to_owned),
            &CommandEnv::default(),
            60,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Timeout,
            1024,
            Some(process),
            RedactionSet::default(),
        )
        .await
}

#[tokio::test]
async fn concurrent_named_launches_report_exactly_one_creation() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let process = ProcessSpec {
        name: Some(ProcessName::new("web")?),
        readiness: None,
    };
    let (first, second) = tokio::join!(
        launch_named(&provider, &lease, Some("/"), process.clone()),
        launch_named(&provider, &lease, Some("/"), process),
    );
    let first = first?;
    let second = second?;
    if first.execution_id != second.execution_id {
        return Err(format!("concurrent named launches created two executions: {first:?}, {second:?}").into());
    }
    let mut origins = [first.origin, second.origin];
    origins.sort_by_key(|origin| match origin {
        CommandLaunchOrigin::Created => 0,
        CommandLaunchOrigin::Reused => 1,
        _ => 2,
    });
    if origins != [CommandLaunchOrigin::Created, CommandLaunchOrigin::Reused] {
        return Err(format!("concurrent named launches did not report one creation: {origins:?}").into());
    }
    api.remote.started.notified().await;
    let processes = provider.list_processes_for_lease(&lease).await;
    if !matches!(&processes, ListProcessesResponse::Processes { processes } if processes.len() == 1) {
        return Err(format!("named launch registered duplicate processes: {processes:?}").into());
    }
    if !matches!(
        provider.poll_command_for_lease(&lease, &first.execution_id).await,
        Some(PollCommandResponse::Running)
    ) {
        return Err("the single named execution is not running".into());
    }
    settle_remote(&provider, &lease, &first.execution_id, &api).await?;
    api.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_named_launch_that_fails_before_start_does_not_leave_a_reusable_process() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    api.remote.resource_present.store(false, Ordering::SeqCst);
    let process = ProcessSpec {
        name: Some(ProcessName::new("web")?),
        readiness: None,
    };
    let failed = launch_named(&provider, &lease, Some("relative"), process.clone()).await;
    if failed.is_ok() {
        return Err(format!("relative cwd inspect failed but the launch succeeded: {failed:?}").into());
    }
    let started = launch_named(&provider, &lease, Some("/"), process).await?;
    if started.origin != CommandLaunchOrigin::Created {
        return Err(format!("a failed named launch left a reusable process: {started:?}").into());
    }
    api.remote.started.notified().await;
    settle_remote(&provider, &lease, &started.execution_id, &api).await?;
    api.shutdown().await?;
    Ok(())
}
