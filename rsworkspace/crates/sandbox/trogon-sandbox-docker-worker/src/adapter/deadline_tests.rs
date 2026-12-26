use std::collections::VecDeque;
use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex as StdMutex, MutexGuard, PoisonError};

use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_providers::{
    CheckpointCreateSpec, CheckpointRestoreSpec, ContainerStartResult, DockerEngine, DockerError,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::support_tests::{TestResult, lease_request};
use docker_api::DockerApi;

type FixtureError = Box<dyn Error + Send + Sync>;

#[derive(Clone, Copy)]
enum SignalReply {
    ApiError,
    Nonzero,
    Success,
}

struct RemoteExecution {
    /// Whether the checkpoint probe's namespace checks run, each in a different network namespace.
    probe_passes: AtomicBool,
    running: AtomicBool,
    started: Notify,
    hold_start: AtomicBool,
    start_entered: Notify,
    allow_start: CancellationToken,
    hold_signal_start: AtomicBool,
    signal_start_entered: Notify,
    allow_signal_start: CancellationToken,
    /// A marked descendant that only a marker scan can signal and clear.
    marked_descendant: AtomicBool,
    release: CancellationToken,
    lose_stream: CancellationToken,
    stdout: StdMutex<Vec<u8>>,
    inspection_observed: Notify,
    marker_attempts: AtomicUsize,
    /// Exec states still to be reported before the command's process exists. Each inspection takes one, and a scan
    /// matches nothing while any is left.
    starting: StdMutex<VecDeque<serde_json::Value>>,
    /// A command that ignores SIGTERM and dies on SIGKILL without its output stream closing: the engine reports the
    /// exec exited while the collector still waits for the stream.
    slow_collector: AtomicBool,
    signal_exit_reads: AtomicUsize,
    signal_reply: StdMutex<SignalReply>,
    inspection_exit: StdMutex<Option<i32>>,
    cleanup_fails: AtomicBool,
    cleanup_ack_only: AtomicBool,
    resource_present: AtomicBool,
    cleanup_attempts: AtomicUsize,
    sidecar_running: AtomicBool,
    /// How many inspections of the killed container are answered before the rest hang.
    stop_answers: AtomicUsize,
    end_inspections: CancellationToken,
    /// The exact container ID the event stream reports removed, if any.
    removal_event_id: StdMutex<Option<String>>,
    /// Whether the container was still present at each image removal.
    image_removals: StdMutex<Vec<bool>>,
}

fn locked<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RemoteExecution {
    fn signal_reply(&self) -> SignalReply {
        *locked(&self.signal_reply)
    }

    fn scan_matches(&self) -> bool {
        matches!(self.signal_reply(), SignalReply::Success) && locked(&self.starting).is_empty()
    }
}

/// The error a fixture engine answers an operation it does not serve with.
pub(super) fn refused(operation: &'static str) -> DockerError {
    DockerError::Api {
        operation,
        source: bollard::errors::Error::DockerResponseServerError {
            status_code: 500,
            message: format!("fixture refused {operation}"),
        },
    }
}

struct CommandEngine(Arc<RemoteExecution>);

#[async_trait::async_trait]
impl DockerEngine for CommandEngine {
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        Ok(Some(image.to_owned()))
    }
    async fn create_and_start(&self, _: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        Err(refused("allocation"))
    }
    async fn inspect(&self, _: &str) -> Result<InspectStatus, DockerError> {
        Err(refused("container"))
    }
    async fn kill(&self, _: &str) -> Result<(), DockerError> {
        self.0.cleanup_attempts.fetch_add(1, Ordering::SeqCst);
        if self.0.cleanup_fails.load(Ordering::SeqCst) {
            return Err(refused("kill"));
        }
        if self.0.cleanup_ack_only.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.0.release.cancel();
        while self.0.running.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        self.0.resource_present.store(false, Ordering::SeqCst);
        Ok(())
    }
    async fn commit(&self, _: &str, _: &str, _: &str) -> Result<String, DockerError> {
        Err(refused("commit"))
    }
    async fn export_rootfs(&self, _: &str) -> Result<Vec<u8>, DockerError> {
        Err(refused("export"))
    }
    async fn import_rootfs(&self, _: &[u8], _: &str, _: &str) -> Result<String, DockerError> {
        Err(refused("import"))
    }
    async fn create_checkpoint_leave_running(&self, _: &str, _: &CheckpointCreateSpec) -> Result<(), DockerError> {
        Err(refused("checkpoint"))
    }
    async fn start_from_checkpoint(&self, _: &str, _: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        Err(refused("restore"))
    }
    async fn create_container_stopped(&self, _: ContainerRunSpec) -> Result<String, DockerError> {
        Err(refused("create"))
    }
    async fn list_by_labels(&self, _: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        Err(refused("list"))
    }
    async fn remove(&self, _: &str) -> Result<(), DockerError> {
        Err(refused("remove"))
    }
}

async fn provider(
    api: &DockerApi,
    client: async_nats::Client,
) -> Result<(DockerWorkerProvider, LeaseId), Box<dyn Error>> {
    provider_with(api, client, Arc::new(CommandEngine(api.remote.clone()))).await
}

async fn provider_with(
    api: &DockerApi,
    client: async_nats::Client,
    engine: Arc<dyn DockerEngine>,
) -> Result<(DockerWorkerProvider, LeaseId), Box<dyn Error>> {
    let mut provider = DockerWorkerProvider::new(
        LocalDockerProvider::new(engine, "unused".into()),
        "unused".into(),
        jetstream::new(client),
        "unused".into(),
        "command-fixture".into(),
        build_oci_client(vec![])?,
        "docker.io".into(),
        None,
        Arc::new(DigestCache::new(8)),
        None,
        None,
        default_warm_pool_config(),
    )?;
    provider.docker = Docker::connect_with_http(&api.endpoint, 30, bollard::API_DEFAULT_VERSION)?;
    let lease_id = LeaseId::new("command-fixture");
    provider.active.lock().await.insert(
        lease_id.as_str().to_owned(),
        ActiveDockerLease {
            runtime_mount: None,
            registration_id: crate::fresh_id::fresh_id(),
            dispatch_target: None,
            dispatch_target_bound: false,
            container_id: "command-fixture".into(),
            snapshot_digest: None,
            snapshot_reference: None,
            checkpoint_image: None,
            memory_mib: 128,
            cpu: 1.0,
            policy_file_path: None,
            sidecar_id: None,
            exposed_port_endpoints: HashMap::new(),
            warm_pool_eligible: false,
            request: Box::new(lease_request("command-fixture")?),
        },
    );
    Ok((provider, lease_id))
}

async fn detached(
    provider: &DockerWorkerProvider,
    lease: &LeaseId,
    timeout: u32,
) -> Result<ExecutionId, Box<dyn Error>> {
    detached_process(provider, lease, timeout, None).await
}

async fn detached_process(
    provider: &DockerWorkerProvider,
    lease: &LeaseId,
    timeout: u32,
    process: Option<ProcessSpec>,
) -> Result<ExecutionId, Box<dyn Error>> {
    Ok(provider
        .run_command_for_lease_detached(
            lease,
            vec!["held-command".into()],
            Some("/".into()),
            &CommandEnv::default(),
            timeout,
            None,
            StreamedOutput::Disabled,
            StdinMode::Closed,
            OutputRetention::Buffer,
            CommandDeadline::Timeout,
            1024,
            process,
        )
        .await?)
}

/// Runs `probe` every 10ms until it yields a value, failing once ten seconds have passed.
async fn until<T, F, Fut>(mut probe: F) -> Result<T, Box<dyn Error>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tick.tick().await;
            if let Some(value) = probe().await {
                break value;
            }
        }
    })
    .await
    .map_err(Into::into)
}

async fn wait_completed(
    provider: &DockerWorkerProvider,
    lease: &LeaseId,
    execution: &ExecutionId,
) -> Result<CommandOutput, Box<dyn Error>> {
    until(|| async {
        match provider.poll_command_for_lease(lease, execution).await {
            Some(PollCommandResponse::Completed(output)) => Some(output),
            _ => None,
        }
    })
    .await
}

async fn settle_remote(
    provider: &DockerWorkerProvider,
    lease: &LeaseId,
    execution: &ExecutionId,
    api: &DockerApi,
) -> TestResult {
    let task = match provider.executions.lock().await.get(execution) {
        Some(ExecutionState::Running { task, .. }) => task.clone(),
        _ => None,
    };
    api.remote.release.cancel();
    wait_completed(provider, lease, execution).await?;
    if let Some(task) = task {
        task.join().await;
    }
    Ok(())
}

async fn wait_uncertain(provider: &DockerWorkerProvider, lease: &LeaseId, execution: &ExecutionId) -> TestResult {
    until(|| async {
        matches!(
            provider.poll_command_for_lease(lease, execution).await,
            Some(PollCommandResponse::Denied(LeaseError::Backend { .. }))
        )
        .then_some(())
    })
    .await
}

async fn retained_task(
    provider: &DockerWorkerProvider,
    execution: &ExecutionId,
) -> Result<Arc<CommandTask>, Box<dyn Error>> {
    match provider.executions.lock().await.get(execution) {
        Some(ExecutionState::Running { task: Some(task), .. }) => Ok(task.clone()),
        _ => Err("uncertain execution must retain its collector".into()),
    }
}

async fn foreground(provider: &DockerWorkerProvider, lease: &LeaseId) -> anyhow::Result<CommandOutput> {
    provider
        .run_command_for_lease(
            lease,
            vec!["held-command".into()],
            Some("/".into()),
            &CommandEnv::default(),
            1,
            None,
            StreamedOutput::Disabled,
            1024,
        )
        .await
}

#[tokio::test]
async fn foreground_timeout_does_not_claim_completion_when_the_signal_fails() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let result = foreground(&provider, &lease).await;
    let still_running = api.remote.running.load(Ordering::SeqCst);
    let scans = api.remote.marker_attempts.load(Ordering::SeqCst);
    let execution = provider
        .executions
        .lock()
        .await
        .keys()
        .next()
        .ok_or("the timed out command stays tracked")?
        .clone();
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert!(still_running);
    assert_eq!(scans, 1);
    assert!(result.is_err(), "the command may still be running: {result:?}");
    Ok(())
}

#[tokio::test]
async fn detached_timeout_does_not_claim_completion_when_the_signal_fails() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 1).await?;
    api.remote.started.notified().await;
    let polled = until(|| async {
        let state = provider.poll_command_for_lease(&lease, &execution).await;
        (!matches!(state, Some(PollCommandResponse::Running))).then_some(state)
    })
    .await?;
    let still_running = api.remote.running.load(Ordering::SeqCst);
    let scans = api.remote.marker_attempts.load(Ordering::SeqCst);
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert!(still_running);
    assert_eq!(scans, 1);
    assert!(
        matches!(polled, Some(PollCommandResponse::Denied(LeaseError::Backend { .. }))),
        "the command may still be running: {polled:?}"
    );
    Ok(())
}

async fn failed_signal_does_not_report_signaled(reply: SignalReply) -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(reply).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    let response = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    let still_running = api.remote.running.load(Ordering::SeqCst);
    let scans = api.remote.marker_attempts.load(Ordering::SeqCst);
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert!(still_running);
    if matches!(reply, SignalReply::Nonzero) {
        assert!(scans > 1, "a scan that matches nothing is repeated");
    } else {
        assert_eq!(scans, 1);
    }
    assert!(
        matches!(response, KillCommandResponse::Denied(LeaseError::Backend { .. })),
        "failed signal delivery must remain an explicit uncertain error: {response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn kill_command_does_not_report_signaled_after_api_failures() -> TestResult {
    failed_signal_does_not_report_signaled(SignalReply::ApiError).await
}

#[tokio::test]
async fn kill_command_does_not_report_signaled_when_no_process_appears() -> TestResult {
    failed_signal_does_not_report_signaled(SignalReply::Nonzero).await
}

/// What Docker and Podman report, in order, after they answer an exec start but before its process exists.
fn starting_states() -> [(&'static str, VecDeque<serde_json::Value>); 2] {
    let states = |exit_code: Option<i32>| {
        [(false, 0), (true, 4242)]
            .map(|(running, pid)| {
                serde_json::json!({
                    "ID":"held", "Running":running, "ExitCode":exit_code, "Pid":pid, "CanRemove":false,
                })
            })
            .into()
    };
    [("docker", states(None)), ("podman", states(Some(0)))]
}

/// A signal sent right after start can scan before the command's process exists (#3625).
#[tokio::test]
async fn kill_waits_for_the_process_of_a_started_exec_to_appear() -> TestResult {
    let server = JetStreamTestServer::start().await;
    for (engine, states) in starting_states() {
        let api = DockerApi::start(SignalReply::Success).await?;
        *locked(&api.remote.starting) = states;
        let (provider, lease) = provider(&api, server.client().await).await?;
        let execution = detached(&provider, &lease, 60).await?;
        api.remote.started.notified().await;
        let response = provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Term)
            .await;
        let signaled = api.remote.release.is_cancelled();
        let scans = api.remote.marker_attempts.load(Ordering::SeqCst);
        settle_remote(&provider, &lease, &execution, &api).await?;
        let shutdown = api.shutdown().await;
        assert_eq!(response, KillCommandResponse::Signaled, "{engine}");
        assert!(signaled, "{engine}: the command must not be left running");
        assert_eq!(
            scans, 3,
            "{engine}: two scans before the process exists, one that finds it"
        );
        shutdown?;
    }
    Ok(())
}

/// A deadline can pass in the same window; the command must still be killed and reported as timed out (#3625).
#[tokio::test]
async fn a_deadline_waits_for_the_process_of_a_started_exec_to_appear() -> TestResult {
    let server = JetStreamTestServer::start().await;
    for (engine, states) in starting_states() {
        let api = DockerApi::start(SignalReply::Success).await?;
        *locked(&api.remote.starting) = states;
        let (provider, lease) = provider(&api, server.client().await).await?;
        let result = foreground(&provider, &lease).await;
        let signaled = api.remote.release.is_cancelled();
        let shutdown = api.shutdown().await;
        assert!(signaled, "{engine}: the command must not be left running: {result:?}");
        assert_eq!(result?.timed_out, CommandTimeoutStatus::TimedOut, "{engine}");
        shutdown?;
    }
    Ok(())
}

#[tokio::test]
async fn kill_waits_for_exec_start_before_signaling_the_command() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    api.remote.hold_start.store(true, Ordering::SeqCst);
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.start_entered.notified().await;
    let kill = provider.kill_command_for_lease(&lease, &execution, UnixSignal::Kill);
    tokio::pin!(kill);
    // Longer than the fixed wait kill once had, after which it reported a live command as unknown.
    let early = tokio::time::timeout(Duration::from_secs(3), &mut kill).await;
    let premature = early.is_ok();
    let early_marker_attempts = api.remote.marker_attempts.load(Ordering::SeqCst);
    api.remote.allow_start.cancel();
    let response = match early {
        Ok(response) => response,
        Err(_) => tokio::time::timeout(Duration::from_secs(5), &mut kill).await?,
    };
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert!(!premature, "a created Docker exec has not started: {response:?}");
    assert_eq!(early_marker_attempts, 0, "an unstarted exec must not be signaled");
    assert!(matches!(response, KillCommandResponse::Signaled));
    Ok(())
}

/// On a loaded engine the collector records a killed command seconds after the engine reports its exec exited. The
/// stop reports the kill the engine confirmed (#3170), and a poll after it agrees that the command ended (#3199).
#[tokio::test]
async fn a_poll_after_a_confirmed_sigkill_reports_the_end_before_the_collector_records_it() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    api.remote.slow_collector.store(true, Ordering::SeqCst);
    *locked(&api.remote.stdout) = b"late-output-sentinel\n".to_vec();
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    let task = retained_task(&provider, &execution).await?;
    let stopped = provider
        .stop_command_for_lease(&lease, &execution, Duration::from_millis(100))
        .await;
    let lagging = provider.poll_command_for_lease(&lease, &execution).await;
    let stopped_again = provider
        .stop_command_for_lease(&lease, &execution, Duration::from_millis(100))
        .await;
    let collector_pending = !task.is_finished();
    api.remote.release.cancel();
    task.join().await;
    let collected = provider.poll_command_for_lease(&lease, &execution).await;
    api.shutdown().await?;
    assert_eq!(
        stopped,
        StopCommandResponse::Stopped {
            signal: StopSignal::Kill
        }
    );
    assert!(collector_pending, "the collector must still be waiting for the stream");
    assert_eq!(
        lagging,
        Some(PollCommandResponse::Completed(CommandOutput {
            exit_code: 137,
            truncated: OutputTruncation::Truncated,
            ..Default::default()
        })),
        "the command ended and its missing output is marked"
    );
    assert_eq!(stopped_again, StopCommandResponse::AlreadyCompleted);
    assert_eq!(
        collected,
        Some(PollCommandResponse::Completed(CommandOutput {
            exit_code: 137,
            stdout: b"late-output-sentinel\n".to_vec(),
            ..Default::default()
        })),
        "the collector still records the real output"
    );
    Ok(())
}

/// Clients keep the first completed answer, so a poll that overtakes the collector waits for the output.
#[tokio::test]
async fn a_poll_after_a_confirmed_sigkill_waits_for_output_that_is_still_arriving() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    api.remote.slow_collector.store(true, Ordering::SeqCst);
    *locked(&api.remote.stdout) = b"late-output-sentinel\n".to_vec();
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    let kill = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    let (polled, ()) = tokio::join!(
        biased;
        provider.poll_command_for_lease(&lease, &execution),
        async { api.remote.release.cancel() }
    );
    api.shutdown().await?;
    assert_eq!(kill, KillCommandResponse::Signaled);
    assert_eq!(
        polled,
        Some(PollCommandResponse::Completed(CommandOutput {
            exit_code: 137,
            stdout: b"late-output-sentinel\n".to_vec(),
            ..Default::default()
        }))
    );
    Ok(())
}

/// A failed deadline kill leaves the termination in doubt; a later stop that confirms it settles that doubt.
#[tokio::test]
async fn a_confirmed_stop_settles_an_earlier_unconfirmed_termination() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 1).await?;
    wait_uncertain(&provider, &lease, &execution).await?;
    let task = retained_task(&provider, &execution).await?;
    api.remote.slow_collector.store(true, Ordering::SeqCst);
    *locked(&api.remote.signal_reply) = SignalReply::Success;
    let stopped = provider
        .stop_command_for_lease(&lease, &execution, Duration::from_millis(100))
        .await;
    let polled = provider.poll_command_for_lease(&lease, &execution).await;
    let collector_pending = !task.is_finished();
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert_eq!(
        stopped,
        StopCommandResponse::Stopped {
            signal: StopSignal::Kill
        }
    );
    assert!(collector_pending, "the collector must still be waiting for the stream");
    assert!(
        matches!(&polled, Some(PollCommandResponse::Completed(output)) if output.exit_code == 137),
        "stop and poll must agree that the command ended: {polled:?}"
    );
    Ok(())
}

/// The command's deadline can fire, and fail to confirm a kill, while the collector of a killed command still lags.
#[tokio::test]
async fn a_late_termination_doubt_does_not_undo_a_confirmed_exit() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    api.remote.slow_collector.store(true, Ordering::SeqCst);
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    let kill = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    DockerWorkerProvider::record_uncertainty(&provider.executions, &execution, "late doubt".into()).await;
    let polled = provider.poll_command_for_lease(&lease, &execution).await;
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert_eq!(kill, KillCommandResponse::Signaled);
    assert!(
        matches!(&polled, Some(PollCommandResponse::Completed(output)) if output.exit_code == 137),
        "a confirmed exit stays confirmed: {polled:?}"
    );
    Ok(())
}

/// The collector records its error shortly before its task ends, and a kill can be confirmed in between.
#[tokio::test]
async fn a_confirmed_exit_keeps_the_error_of_a_collector_that_is_still_ending() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    api.remote.slow_collector.store(true, Ordering::SeqCst);
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    let lost = Err(anyhow::anyhow!("output stream lost"));
    DockerWorkerProvider::record_command_result(&provider.executions, &lease, &execution, &lost).await;
    let kill = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    let polled = provider.poll_command_for_lease(&lease, &execution).await;
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert_eq!(kill, KillCommandResponse::Signaled);
    assert!(
        matches!(&polled, Some(PollCommandResponse::Denied(LeaseError::Backend { message })) if message == "output stream lost"),
        "the lost output must stay visible: {polled:?}"
    );
    Ok(())
}

/// A killed process is neither listed as running nor handed to a new start of its name while its output is pending.
#[tokio::test]
async fn a_confirmed_kill_ends_a_named_process_before_the_collector_records_it() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    api.remote.slow_collector.store(true, Ordering::SeqCst);
    let (provider, lease) = provider(&api, server.client().await).await?;
    let spec = ProcessSpec {
        name: Some(ProcessName::new("server")?),
        readiness: None,
    };
    let first = detached_process(&provider, &lease, 60, Some(spec.clone())).await?;
    api.remote.started.notified().await;
    let task = retained_task(&provider, &first).await?;
    let kill = provider.kill_command_for_lease(&lease, &first, UnixSignal::Kill).await;
    let listed = provider.list_processes_for_lease(&lease).await;
    let second = detached_process(&provider, &lease, 60, Some(spec)).await?;
    let collector_pending = !task.is_finished();
    provider.cancel(&lease).await?;
    api.shutdown().await?;
    assert_eq!(kill, KillCommandResponse::Signaled);
    assert!(collector_pending, "the collector must still be waiting for the stream");
    let ListProcessesResponse::Processes { processes } = listed else {
        return Err("the lease lists its processes".into());
    };
    assert_eq!(
        processes.into_iter().map(|process| process.state).collect::<Vec<_>>(),
        [ProcessState::Exited { exit_code: 137 }]
    );
    assert_ne!(first, second, "a start of the name must not reuse the killed process");
    Ok(())
}

#[tokio::test]
async fn confirmed_kill_preserves_foreground_timeout_output() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let result = foreground(&provider, &lease).await;
    let signal_exit_reads = api.remote.signal_exit_reads.load(Ordering::SeqCst);
    api.shutdown().await?;
    let output = result?;
    assert_eq!(signal_exit_reads, 1, "the successful signal exit was inspected");
    assert_eq!(output.timed_out, CommandTimeoutStatus::TimedOut);
    assert_eq!(output.exit_code, -1);
    assert_eq!(output.stderr, b"command timed out after 1s");
    Ok(())
}

#[tokio::test]
async fn failed_timeout_keeps_the_original_collector_until_a_successful_kill_retry() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 1).await?;
    wait_uncertain(&provider, &lease, &execution).await?;
    let task = retained_task(&provider, &execution).await?;
    let retained_stream = !task.is_finished() && api.remote.running.load(Ordering::SeqCst);
    *locked(&api.remote.signal_reply) = SignalReply::Success;
    let retry = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    let output = wait_completed(&provider, &lease, &execution).await?;
    task.join().await;
    let settled = task.is_finished() && !api.remote.running.load(Ordering::SeqCst);
    api.shutdown().await?;
    assert!(
        retained_stream,
        "the failed timeout must retain its original stream owner"
    );
    assert_eq!(retry, KillCommandResponse::Signaled);
    assert!(settled);
    assert_eq!(output.exit_code, 137);
    assert_eq!(output.timed_out, CommandTimeoutStatus::WithinDeadline);
    Ok(())
}

#[tokio::test]
async fn failed_lease_cleanup_retains_uncertain_execution_until_confirmed_disposal() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 1).await?;
    wait_uncertain(&provider, &lease, &execution).await?;
    let task = retained_task(&provider, &execution).await?;
    api.remote.cleanup_fails.store(true, Ordering::SeqCst);
    let first = provider.cancel(&lease).await;
    let retained = provider.executions.lock().await.contains_key(&execution) && !task.is_finished();
    api.remote.cleanup_fails.store(false, Ordering::SeqCst);
    let retry = provider.cancel(&lease).await;
    let forgotten = !provider.executions.lock().await.contains_key(&execution);
    let settled = task.is_finished() && !api.remote.running.load(Ordering::SeqCst);
    let attempts = api.remote.cleanup_attempts.load(Ordering::SeqCst);
    api.shutdown().await?;
    assert!(first.is_err());
    assert!(retained, "failed disposal must retain the command and its stream owner");
    retry?;
    assert!(forgotten && settled, "confirmed lease disposal must join its collector");
    assert_eq!(attempts, 2);
    Ok(())
}

#[tokio::test]
async fn delayed_collection_preserves_an_already_exited_native_status() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    *locked(&api.remote.inspection_exit) = Some(124);
    *locked(&api.remote.stdout) = b"late-output-sentinel\n".to_vec();
    let (provider, lease) = provider(&api, server.client().await).await?;
    let run = foreground(&provider, &lease);
    let (result, stream_was_delayed) = tokio::join!(run, async {
        api.remote.inspection_observed.notified().await;
        let was_held = api.remote.running.load(Ordering::SeqCst);
        api.remote.release.cancel();
        was_held
    });
    api.shutdown().await?;
    assert!(
        stream_was_delayed,
        "the output stream must lag behind native exit observation"
    );
    let output = result?;
    assert_eq!(output.exit_code, 124);
    assert_eq!(output.timed_out, CommandTimeoutStatus::WithinDeadline);
    assert_eq!(output.stdout, b"late-output-sentinel\n");
    Ok(())
}

#[tokio::test]
async fn kill_after_a_failed_collector_preserves_output_uncertainty_until_lease_disposal() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    let task = retained_task(&provider, &execution).await?;
    api.remote.lose_stream.cancel();
    wait_uncertain(&provider, &lease, &execution).await?;
    task.join().await;
    let collector_failed_while_running = task.is_finished() && api.remote.running.load(Ordering::SeqCst);
    *locked(&api.remote.signal_reply) = SignalReply::Success;
    let kill = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    let result = provider.poll_command_for_lease(&lease, &execution).await;
    let cleanup = provider.cancel(&lease).await;
    let forgotten = !provider.executions.lock().await.contains_key(&execution);
    api.shutdown().await?;
    assert!(collector_failed_while_running);
    assert_eq!(kill, KillCommandResponse::Signaled);
    assert!(
        matches!(result, Some(PollCommandResponse::Denied(LeaseError::Backend { .. }))),
        "process exit cannot invent unavailable output: {result:?}"
    );
    cleanup?;
    assert!(forgotten);
    Ok(())
}

#[tokio::test]
async fn accepted_container_kill_retains_custody_until_exact_resource_absence() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    let task = retained_task(&provider, &execution).await?;
    api.remote.cleanup_ack_only.store(true, Ordering::SeqCst);
    let result = provider.cancel(&lease).await;
    let actual_resource = provider.docker.inspect_container("command-fixture", None).await?;
    let native = provider.native_handle_for_lease(&lease).await;
    let retained_collector = !task.is_finished();
    let still_running = api.remote.running.load(Ordering::SeqCst);
    api.remote.cleanup_ack_only.store(false, Ordering::SeqCst);
    api.remote.resource_present.store(false, Ordering::SeqCst);
    api.remote.release.cancel();
    until(|| async { (!api.remote.running.load(Ordering::SeqCst)).then_some(()) }).await?;
    let retry = provider.cancel(&lease).await;
    task.join().await;
    let forgotten = !provider.executions.lock().await.contains_key(&execution);
    let absent = matches!(
        provider.docker.inspect_container("command-fixture", None).await,
        Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. })
    );
    api.shutdown().await?;
    assert_eq!(actual_resource.id.as_deref(), Some("command-fixture"));
    assert!(
        still_running,
        "accepted kill must not stand in for actual resource termination"
    );
    assert!(
        result.is_err(),
        "an accepted kill with an extant exact resource must remain uncertain"
    );
    assert!(
        matches!(native, trogon_sandbox_contract::NativeHandleResponse::Available(handle) if handle.vendor_id == "command-fixture"),
        "the exact lease resource receipt must survive unconfirmed cleanup"
    );
    assert!(
        retained_collector,
        "unconfirmed cleanup must retain the original stream owner"
    );
    retry?;
    assert!(forgotten && absent && task.is_finished());
    Ok(())
}

/// A worker that drops a request before writing it (#3194) must not fail the fixture's shutdown.
#[tokio::test]
async fn the_fake_api_accepts_a_client_that_hangs_up_before_its_request() -> TestResult {
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let address = api.endpoint.trim_start_matches("http://").to_string();
    drop(TcpStream::connect(&address).await?);
    // The fixture accepts in order, so an answer on a later connection means it took the dropped one too.
    let mut later = TcpStream::connect(&address).await?;
    later
        .write_all(b"GET /v1.47/info HTTP/1.1\r\nHost: fixture\r\n\r\n")
        .await?;
    let mut answer = Vec::new();
    later.read_to_end(&mut answer).await?;
    assert!(
        answer.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
    api.shutdown().await
}

mod checkpoint_probe_tests;
mod command_signal_tests;
mod cpu_limit_tests;
mod docker_api;
mod guest_platform_tests;
mod named_launch_tests;
mod targeted_cleanup_tests;
mod teardown_tests;

/// A command whose family overflowed the tracking bound is never answered as already completed or
/// stopped — not even through the scan-finds-nothing, exec-is-gone path — because an untracked
/// survivor may remain.
#[tokio::test]
async fn an_overflowed_family_is_never_answered_completed_or_stopped_after_the_exec_ended() -> TestResult {
    let server = JetStreamTestServer::start().await;
    // The marker scan finds nothing (exit 1) and the exec is already gone: the exact path that
    // would otherwise answer already-completed.
    let api = DockerApi::start(SignalReply::Nonzero).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    // The family overflowed the tracking bound: an untracked survivor may remain.
    if let Some(state) = provider.executions.lock().await.get_mut(&execution) {
        state.set_family_overflow();
    }
    // The command ends and its collector records the output; the tracked family is empty.
    api.remote.release.cancel();
    wait_completed(&provider, &lease, &execution).await?;
    let kill = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    let stop = provider
        .stop_command_for_lease(&lease, &execution, Duration::from_millis(50))
        .await;
    api.shutdown().await?;
    assert!(
        matches!(&kill, KillCommandResponse::Denied(LeaseError::Backend { message }) if message.contains("tracking bound")),
        "an overflowed command must not answer already completed: {kill:?}"
    );
    assert!(
        matches!(&stop, StopCommandResponse::Denied(LeaseError::Backend { message }) if message.contains("tracking bound")),
        "an overflowed command must not answer stopped: {stop:?}"
    );
    Ok(())
}
