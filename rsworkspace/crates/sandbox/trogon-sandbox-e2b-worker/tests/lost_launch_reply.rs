#![cfg(target_os = "linux")]

//! envd ran the launcher, or may still run it, and the worker never saw its reply.

mod custody_proxy_support;
mod launch_scope_support;
mod native_command_support;
mod test_support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use custody_proxy_support::{CustodyProxy, Delivery};
use launch_scope_support::{configured, plain, verified};
use native_command_support::command_deadline_support::{Reply, Request, TestResult, exec, lease_sandbox, run_request};
use native_command_support::{Boxed, Guest, NativeEnvd, is_launch, start};
use serde_json::{Value, json};
use trogon_sandbox_contract::{
    CancelCommandLaunchRequest, CancelCommandLaunchResponse, KillCommandRequest, KillCommandResponse, LaunchKey,
    LeaseError, LeaseId, ListProcessesResponse, PollCommandResponse, ProcessInfo, ProviderKind, RunCommandRequest,
    RunCommandResponse, UnixSignal,
};
use trogon_sandbox_e2b_worker::{E2bExec, LeaseSandbox};
use trogon_sandbox_protocol::{DispatchSigner, DispatchVerifier, EnforcementMode, EpochMode, subjects};

const LEASE: &str = "lost-launch-reply";
const EFFECT: &str = "effect";

/// Keeps writing to its effect file, so a command that still runs is visible.
const WRITE_FOREVER: &str = r#"while :; do printf x >>"$1"; sleep 0.01; done"#;

fn command(guest: &Guest, options: Value) -> TestResult<RunCommandRequest> {
    let effect = guest.path(EFFECT);
    let mut request = json!({
        "lease_id": LEASE, "command": ["bash", "-c", WRITE_FOREVER, "effect", effect.to_string_lossy()],
        "run_as_user": "root", "detached": true, "deadline": "lease",
    });
    if let (Some(request), Value::Object(options)) = (request.as_object_mut(), options) {
        request.extend(options);
    }
    run_request(request)
}

fn written(guest: &Guest) -> Result<usize, Boxed> {
    Ok(guest.effect(EFFECT)?.map_or(0, |bytes| bytes.len()))
}

/// Waits until the command wrote something, so its reply is lost after it really ran.
fn await_effect(guest: &Guest) -> Result<(), Boxed> {
    for _ in 0..500 {
        if written(guest)? > 0 {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err("the command never ran".into())
}

/// Runs the launcher and the command, and loses the reply.
fn lose_reply(guest: &Arc<Guest>, request: &Request) -> Result<Option<Reply>, Boxed> {
    if !is_launch(request) {
        return Ok(None);
    }
    start(guest, request)?;
    await_effect(guest)?;
    Ok(Some(Reply::cut_short()))
}

async fn processes(exec: &E2bExec, sandbox: &LeaseSandbox) -> TestResult<Vec<ProcessInfo>> {
    match exec.handle_list_processes(sandbox, LEASE).await {
        ListProcessesResponse::Processes { processes } => Ok(processes),
        refused => Err(format!("the list was refused: {refused:?}").into()),
    }
}

/// Whether the command still writes, observed over many of its write intervals.
async fn still_writes(guest: &Guest) -> TestResult<bool> {
    let before = plain(written(guest))?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(plain(written(guest))? != before)
}

/// The launch must fail and leave nothing: no process, no directory and no listed command.
async fn a_lost_reply_leaves_nothing(options: Value) -> TestResult {
    let guest = plain(Guest::create())?;
    let envd = plain(NativeEnvd::start_with(guest.clone(), lose_reply).await)?;
    let observed = async {
        let (exec, sandbox) = (exec()?, lease_sandbox(&envd.url, LEASE)?);
        let response = exec.handle_run_command(&sandbox, &command(&guest, options)?).await;
        let members = plain(guest.group_members(plain(guest.last_binding())?))?;
        Ok::<_, Box<dyn std::error::Error>>((
            response,
            members,
            still_writes(&guest).await?,
            plain(guest.execution_paths())?,
            processes(&exec, &sandbox).await?,
        ))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (response, members, writes, paths, listed) = observed?;
    assert!(matches!(response, RunCommandResponse::Denied(_)), "{response:?}");
    assert!(members.is_empty() && !writes, "the command still runs: {members:?}");
    assert!(paths.is_empty(), "the launch left {paths:?}");
    assert!(listed.is_empty(), "a settled launch is still listed: {listed:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_reply_stops_a_command_that_has_no_deadline() -> TestResult {
    a_lost_reply_leaves_nothing(json!({})).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_reply_stops_a_command_with_a_timeout_and_its_watchdog() -> TestResult {
    a_lost_reply_leaves_nothing(json!({"deadline": "timeout", "timeout_seconds": 60})).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_reply_stops_a_keyed_command() -> TestResult {
    a_lost_reply_leaves_nothing(json!({"launch_key": "lost-keyed"})).await
}

/// envd ends the launcher's stream properly, but what it printed is not an identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_identity_stops_the_command() -> TestResult {
    let guest = plain(Guest::create())?;
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), |guest, request| {
            Ok(lose_reply(guest, request)?.map(|_| Reply::process(b"not an identity\n", 0)))
        })
        .await,
    )?;
    let observed = async {
        let (exec, sandbox) = (exec()?, lease_sandbox(&envd.url, LEASE)?);
        let response = exec.handle_run_command(&sandbox, &command(&guest, json!({}))?).await;
        Ok::<_, Box<dyn std::error::Error>>((response, still_writes(&guest).await?, plain(guest.execution_paths())?))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (response, writes, paths) = observed?;
    assert!(matches!(response, RunCommandResponse::Denied(_)), "{response:?}");
    assert!(!writes, "the command still runs");
    assert!(paths.is_empty(), "the launch left {paths:?}");
    Ok(())
}

/// The settling script's own reply is lost as well; repeating it must still succeed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settling_survives_losing_its_own_reply() -> TestResult {
    let guest = plain(Guest::create())?;
    let helpers = AtomicUsize::new(0);
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), move |guest, request| {
            if !is_launch(request) && helpers.fetch_add(1, Ordering::SeqCst) == 0 {
                start(guest, request)?;
                return Ok(Some(Reply::cut_short()));
            }
            lose_reply(guest, request)
        })
        .await,
    )?;
    let observed = async {
        let (exec, sandbox) = (exec()?, lease_sandbox(&envd.url, LEASE)?);
        exec.handle_run_command(&sandbox, &command(&guest, json!({}))?).await;
        Ok::<_, Box<dyn std::error::Error>>((
            still_writes(&guest).await?,
            plain(guest.execution_paths())?,
            processes(&exec, &sandbox).await?,
        ))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (writes, paths, listed) = observed?;
    assert!(!writes, "the command still runs");
    // The repeat cannot tell a settled launch from one that never began, so it may leave its empty marker.
    assert!(!paths.iter().any(|path| path.is_dir()), "the launch left {paths:?}");
    assert!(listed.is_empty(), "a settled launch is still listed: {listed:?}");
    Ok(())
}

/// The guest cannot signal, so the command survives and the caller must be able to find and kill it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_that_could_not_be_stopped_stays_listed_until_the_caller_kills_it() -> TestResult {
    let guest = plain(Guest::create())?;
    let helpers = AtomicUsize::new(0);
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), move |guest, request| {
            if is_launch(request) || helpers.fetch_add(1, Ordering::SeqCst) > 0 {
                return lose_reply(guest, request);
            }
            let mut frame = request.frame();
            for arg in frame["process"]["args"].as_array_mut().into_iter().flatten() {
                if let Some(text) = arg.as_str() {
                    *arg = json!(text.replace(r#"kill -s "$s" -- "-$p""#, "false"));
                }
            }
            let mut powerless = request.clone();
            powerless.body.truncate(5);
            powerless.body.extend(serde_json::to_vec(&frame)?);
            start(guest, &powerless).map(Some)
        })
        .await,
    )?;
    let observed = async {
        let (exec, sandbox) = (exec()?, lease_sandbox(&envd.url, LEASE)?);
        let response = exec.handle_run_command(&sandbox, &command(&guest, json!({}))?).await;
        let survived = still_writes(&guest).await?;
        let listed = processes(&exec, &sandbox).await?;
        let execution_id = listed.first().ok_or("the command is not listed")?.execution_id.clone();
        let request = KillCommandRequest {
            lease_id: LeaseId::new(LEASE),
            execution_id: execution_id.clone(),
            signal: UnixSignal::Kill,
        };
        let killed = exec.handle_kill_command(&sandbox, LEASE, &request).await;
        let polled = exec.handle_poll_command(&sandbox, LEASE, execution_id.as_str()).await;
        Ok::<_, Box<dyn std::error::Error>>((response, survived, killed, polled))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (response, survived, killed, polled) = observed?;
    assert!(survived, "the fixture must keep the command alive");
    assert!(
        matches!(response, RunCommandResponse::Denied(LeaseError::Backend { .. })),
        "{response:?}"
    );
    assert!(matches!(killed, KillCommandResponse::Signaled), "{killed:?}");
    assert!(matches!(polled, PollCommandResponse::Completed(_)), "{polled:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launcher_that_arrives_after_the_launch_was_settled_never_runs_the_command() -> TestResult {
    let guest = plain(Guest::create())?;
    let delayed = Arc::new(Mutex::new(None));
    let held = delayed.clone();
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), move |_, request| {
            if !is_launch(request) {
                return Ok(None);
            }
            *held.lock().map_err(|_| "the held request is poisoned")? = Some(request.clone());
            Ok(Some(Reply::cut_short()))
        })
        .await,
    )?;
    let observed = async {
        let (exec, sandbox) = (exec()?, lease_sandbox(&envd.url, LEASE)?);
        exec.handle_run_command(&sandbox, &command(&guest, json!({}))?).await;
        let request = delayed
            .lock()
            .map_err(|_| "the held request is poisoned")?
            .take()
            .ok_or("the worker launched nothing")?;
        plain(start(&guest, &request))?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok::<_, Box<dyn std::error::Error>>((plain(written(&guest))?, plain(guest.execution_paths())?))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (written, paths) = observed?;
    assert_eq!(written, 0, "the late launcher ran the command");
    assert!(!paths.iter().any(|path| path.is_dir()), "the launch left {paths:?}");
    Ok(())
}

/// Settling may meet the launcher at any point of its work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launcher_still_at_work_cannot_outlive_its_settlement() -> TestResult {
    for delay in (0..60).step_by(4) {
        let guest = plain(Guest::create())?;
        let launcher = Arc::new(Mutex::new(None));
        let running = launcher.clone();
        let envd = plain(
            NativeEnvd::start_with(guest.clone(), move |guest, request| {
                if !is_launch(request) {
                    return Ok(None);
                }
                let (guest, request) = (guest.clone(), request.clone());
                let thread = std::thread::spawn(move || start(&guest, &request).map(|_| ()));
                *running.lock().map_err(|_| "the launcher is poisoned")? = Some(thread);
                std::thread::sleep(Duration::from_millis(delay));
                Ok(Some(Reply::cut_short()))
            })
            .await,
        )?;
        let observed = async {
            let (exec, sandbox) = (exec()?, lease_sandbox(&envd.url, LEASE)?);
            exec.handle_run_command(&sandbox, &command(&guest, json!({}))?).await;
            let thread = launcher
                .lock()
                .map_err(|_| "the launcher is poisoned")?
                .take()
                .ok_or("the worker launched nothing")?;
            plain(thread.join().map_err(|_| "the launcher thread panicked")?)?;
            Ok::<_, Box<dyn std::error::Error>>((
                still_writes(&guest).await?,
                plain(guest.execution_paths())?,
                processes(&exec, &sandbox).await?,
            ))
        }
        .await;
        envd.shutdown().await;
        plain(guest.cleanup())?;
        let (writes, paths, listed) = observed?;
        assert!(
            !writes,
            "the command still runs when its reply is lost after {delay} ms"
        );
        assert!(
            !paths.iter().any(|path| path.is_dir()),
            "losing the reply after {delay} ms left {paths:?}"
        );
        assert!(listed.is_empty(), "a settled launch is still listed: {listed:?}");
    }
    Ok(())
}

/// A verified launch and its cancellation, through the same entry points a worker uses.
struct Cancellable {
    exec: E2bExec,
    sandbox: LeaseSandbox,
    request: RunCommandRequest,
}

impl Cancellable {
    fn new(custody: &async_nats::Client, envd: &NativeEnvd, guest: &Guest) -> TestResult<Self> {
        Ok(Self {
            exec: configured(async_nats::jetstream::new(custody.clone()))?,
            sandbox: lease_sandbox(&envd.url, LEASE)?,
            request: command(
                guest,
                json!({"launch_key": "lost-cancellable", "require_launch_cancellation": true}),
            )?,
        })
    }

    async fn launch(&self) -> TestResult<RunCommandResponse> {
        let subject = subjects::provider_run_command(ProviderKind::E2b, &self.request.lease_id);
        let (scope, payload) = verified(&self.request, &subject, LEASE)?;
        Ok(self
            .exec
            .handle_run_command_with_scope(&self.sandbox, &self.request, &scope, &payload)
            .await)
    }

    async fn cancel(&self) -> TestResult<CancelCommandLaunchResponse> {
        let request = CancelCommandLaunchRequest {
            lease_id: self.request.lease_id.clone(),
            launch_key: LaunchKey::new("lost-cancellable")?,
        };
        let subject = subjects::provider_cancel_command_launch(ProviderKind::E2b, &request.lease_id);
        let (scope, payload) = verified(&request, &subject, LEASE)?;
        Ok(self
            .exec
            .handle_cancel_command_launch_with_scope(&self.sandbox, &request, &scope, &payload)
            .await)
    }
}

/// Runs the launcher, whose command waits for its release, and loses the reply.
fn lose_held_reply(guest: &Arc<Guest>, request: &Request) -> Result<Option<Reply>, Boxed> {
    if !is_launch(request) {
        return Ok(None);
    }
    start(guest, request)?;
    Ok(Some(Reply::cut_short()))
}

/// A cancellable command only starts once its durable record says so, which a lost launch reply never reaches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_reply_settles_a_cancellable_command_that_never_started() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let envd = plain(NativeEnvd::start_with(guest.clone(), lose_held_reply).await)?;
    let observed = async {
        let launch = Cancellable::new(&broker.client, &envd, &guest)?;
        let response = launch.launch().await?;
        let members = plain(guest.group_members(plain(guest.last_binding())?))?;
        let paths = plain(guest.execution_paths())?;
        let retried = launch.launch().await?;
        let canceled = launch.cancel().await?;
        Ok::<_, Box<dyn std::error::Error>>((response, members, paths, retried, canceled, plain(written(&guest))?))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (response, members, paths, retried, canceled, written) = observed?;
    assert!(matches!(response, RunCommandResponse::Denied(_)), "{response:?}");
    assert_eq!(written, 0, "the command ran without durable custody");
    assert!(members.is_empty(), "the idle runner survived: {members:?}");
    assert!(paths.is_empty(), "the launch left {paths:?}");
    assert!(
        matches!(&retried, RunCommandResponse::Denied(LeaseError::Backend { message }) if message.contains("failed before its command started")),
        "{retried:?}"
    );
    assert_eq!(canceled, CancelCommandLaunchResponse::Canceled { execution_id: None });
    Ok(())
}

/// The durable record moves to preparing, and only its reply is lost: the launch ends, and nothing ever started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_whose_preparing_write_lost_its_reply_ends_as_failed() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let proxy = plain(
        CustodyProxy::start(broker.address().to_owned(), |bytes| {
            if writes(bytes, "preparing") {
                Delivery::LoseReply
            } else {
                Delivery::Deliver
            }
        })
        .await,
    )?;
    let guest = plain(Guest::create())?;
    let envd = plain(NativeEnvd::start(guest.clone()).await)?;
    let observed = async {
        let launch = Cancellable::new(&plain(proxy.client().await)?, &envd, &guest)?;
        let response = launch.launch().await?;
        let retried = launch.launch().await?;
        let canceled = launch.cancel().await?;
        Ok::<_, Box<dyn std::error::Error>>((
            response,
            retried,
            canceled,
            plain(guest.execution_paths())?,
            guest.bootstrap_calls.load(Ordering::SeqCst),
        ))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (response, retried, canceled, paths, bootstraps) = observed?;
    assert!(
        matches!(response, RunCommandResponse::Denied(LeaseError::Backend { .. })),
        "{response:?}"
    );
    assert!(
        matches!(&retried, RunCommandResponse::Denied(LeaseError::Backend { message }) if message.contains("failed before its command started")),
        "{retried:?}"
    );
    assert_eq!(canceled, CancelCommandLaunchResponse::Canceled { execution_id: None });
    assert!(paths.is_empty(), "the launch left {paths:?}");
    assert_eq!(bootstraps, 0, "the launcher ran without a confirmed record");
    Ok(())
}

/// The settling script is held until a cancellation has written its intent to the durable record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_while_a_lost_launch_is_being_settled_is_answered_once_it_is() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let settling = Arc::new(tokio::sync::Notify::new());
    let (resume, resumed) = std::sync::mpsc::channel::<()>();
    let (reached, resumed) = (settling.clone(), Mutex::new(resumed));
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), move |guest, request| {
            if !is_launch(request) {
                reached.notify_one();
                let resumed = resumed.lock().map_err(|_| "the settlement is poisoned")?;
                // Every later script of this launch finds the sender gone and goes straight on.
                let _ = resumed.recv_timeout(Duration::from_secs(20));
            }
            lose_held_reply(guest, request)
        })
        .await,
    )?;
    let observed = async {
        let launch = Cancellable::new(&broker.client, &envd, &guest)?;
        let (response, during) = tokio::join!(launch.launch(), async {
            settling.notified().await;
            let during = launch.cancel().await;
            drop(resume);
            during
        });
        Ok::<_, Box<dyn std::error::Error>>((response?, during?, launch.cancel().await?, launch.launch().await?))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (response, during, after, retried) = observed?;
    assert!(
        matches!(response, RunCommandResponse::Denied(LeaseError::Backend { .. })),
        "{response:?}"
    );
    assert!(
        matches!(during, CancelCommandLaunchResponse::Pending { .. }),
        "{during:?}"
    );
    assert_eq!(after, CancelCommandLaunchResponse::Canceled { execution_id: None });
    assert!(
        matches!(retried, RunCommandResponse::Denied(LeaseError::InvalidSpec { .. })),
        "{retried:?}"
    );
    Ok(())
}

/// The worker refuses to use a record store that could expire its records, so this makes custody unavailable.
async fn expire_custody(context: &async_nats::jetstream::Context, max_age: Duration) -> Result<(), Boxed> {
    let mut config = context
        .get_stream("KV_sandbox-e2b-command-custody")
        .await?
        .cached_info()
        .config
        .clone();
    config.max_age = max_age;
    context.update_stream(config).await?;
    Ok(())
}

/// What is left of a cancellable launch whose custody was lost between the launcher's reply and the bound record.
struct Unbound {
    launched: RunCommandResponse,
    members: Vec<u32>,
    paths: Vec<std::path::PathBuf>,
    retried: RunCommandResponse,
    canceled: CancelCommandLaunchResponse,
}

/// Custody comes back when the worker settles the launch, or only once the launch has failed.
async fn launch_unbound(recovers: bool) -> TestResult<Unbound> {
    let broker = test_support::LocalNats::start().await;
    let context = async_nats::jetstream::new(broker.client.clone());
    let guest = plain(Guest::create())?;
    let custody = context.clone();
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), move |guest, request| {
            let expire = |max_age| {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(expire_custody(&custody, max_age))
                })
            };
            if is_launch(request) {
                let reply = start(guest, request)?;
                expire(Duration::from_secs(3600))?;
                return Ok(Some(reply));
            }
            if recovers {
                expire(Duration::ZERO)?;
            }
            Ok(None)
        })
        .await,
    )?;
    let observed = async {
        let launch = Cancellable::new(&broker.client, &envd, &guest)?;
        let launched = launch.launch().await?;
        let members = plain(guest.group_members(plain(guest.last_binding())?))?;
        let paths = plain(guest.execution_paths())?;
        plain(expire_custody(&context, Duration::ZERO).await)?;
        let (retried, canceled) = (launch.launch().await?, launch.cancel().await?);
        assert_eq!(plain(written(&guest))?, 0, "the command ran without durable custody");
        Ok::<_, Box<dyn std::error::Error>>(Unbound {
            launched,
            members,
            paths,
            retried,
            canceled,
        })
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let unbound = observed?;
    assert!(
        matches!(unbound.launched, RunCommandResponse::Denied(_)),
        "{:?}",
        unbound.launched
    );
    assert!(
        unbound.members.is_empty(),
        "the idle runner survived: {:?}",
        unbound.members
    );
    assert!(unbound.paths.is_empty(), "the launch left {:?}", unbound.paths);
    Ok(unbound)
}

fn failed_with(response: &RunCommandResponse, fragment: &str) -> bool {
    matches!(response, RunCommandResponse::Denied(LeaseError::Backend { message }) if message.contains(fragment))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_that_fails_before_it_is_bound_leaves_nothing_and_ends_its_record() -> TestResult {
    let unbound = launch_unbound(true).await?;
    assert!(
        failed_with(&unbound.retried, "failed before its command started"),
        "{:?}",
        unbound.retried
    );
    assert_eq!(
        unbound.canceled,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unbound_launch_whose_end_cannot_be_recorded_leaves_nothing_but_stays_pending() -> TestResult {
    let unbound = launch_unbound(false).await?;
    assert!(
        failed_with(&unbound.retried, "pending its original native bootstrap"),
        "{:?}",
        unbound.retried
    );
    assert!(
        matches!(unbound.canceled, CancelCommandLaunchResponse::Pending { .. }),
        "{:?}",
        unbound.canceled
    );
    Ok(())
}

/// What a bound launch that failed before its release left behind, and what it then answers.
#[derive(Debug)]
struct Unreleased {
    launched: RunCommandResponse,
    members: Vec<u32>,
    paths: Vec<std::path::PathBuf>,
    retried: RunCommandResponse,
    canceled: CancelCommandLaunchResponse,
    written: usize,
}

impl Unreleased {
    async fn observe(launch: &Cancellable, guest: &Guest) -> TestResult<Self> {
        Ok(Self {
            launched: launch.launch().await?,
            members: plain(guest.group_members(plain(guest.last_binding())?))?,
            paths: plain(guest.execution_paths())?,
            retried: launch.launch().await?,
            canceled: launch.cancel().await?,
            written: plain(written(guest))?,
        })
    }

    fn assert_nothing_left(&self) {
        assert!(matches!(self.launched, RunCommandResponse::Denied(_)), "{self:?}");
        assert_eq!(self.written, 0, "the command ran although its launch failed");
        assert!(self.members.is_empty(), "the idle runner survived: {self:?}");
        assert!(self.paths.is_empty(), "the launch left its directory: {self:?}");
    }

    fn assert_failed(&self) {
        self.assert_nothing_left();
        assert!(
            failed_with(&self.retried, "failed before its command started"),
            "{self:?}"
        );
        assert_eq!(
            self.canceled,
            CancelCommandLaunchResponse::Canceled { execution_id: None }
        );
    }
}

/// Whether these bytes write a record of `phase` that nobody has asked to cancel.
fn writes(bytes: &str, phase: &str) -> bool {
    bytes.contains(&format!(r#""phase":"{phase}""#)) && bytes.contains(r#""cancel_requested":false"#)
}

/// A launch whose worker reaches its record store through `decide`.
async fn launch_losing(decide: impl Fn(&str) -> Delivery + Send + Sync + 'static) -> TestResult<Unreleased> {
    let broker = test_support::LocalNats::start().await;
    let proxy = plain(CustodyProxy::start(broker.address().to_owned(), decide).await)?;
    let guest = plain(Guest::create())?;
    let envd = plain(NativeEnvd::start(guest.clone()).await)?;
    let observed = async {
        let launch = Cancellable::new(&plain(proxy.client().await)?, &envd, &guest)?;
        Unreleased::observe(&launch, &guest).await
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    observed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bound_launch_whose_running_record_is_lost_ends_as_failed() -> TestResult {
    for lost in [Delivery::Lose, Delivery::LoseReply] {
        launch_losing(move |bytes| {
            if writes(bytes, "running") {
                lost
            } else {
                Delivery::Deliver
            }
        })
        .await?
        .assert_failed();
    }
    Ok(())
}

/// The bind is stored, but neither its reply nor the end of the launch reaches the other side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bound_launch_whose_end_cannot_be_recorded_is_still_canceled() -> TestResult {
    let ended = launch_losing(|bytes| {
        if writes(bytes, "bound") {
            Delivery::LoseReply
        } else if writes(bytes, "failed") {
            Delivery::Lose
        } else {
            Delivery::Deliver
        }
    })
    .await?;
    ended.assert_nothing_left();
    assert!(
        failed_with(&ended.retried, "pending its original native bootstrap"),
        "{ended:?}"
    );
    assert!(
        matches!(ended.canceled, CancelCommandLaunchResponse::Canceled { .. }),
        "{ended:?}"
    );
    Ok(())
}

/// The dispatch fence loses its journal while the launch records that it is running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_refused_by_its_fence_before_release_ends_as_failed() -> TestResult {
    let directory = tempfile::tempdir()?;
    let journal = directory.path().join("fence");
    let signer = DispatchSigner::new("lost-launch-fence", [7; 32]);
    let fence = DispatchVerifier::new(EnforcementMode::Require)
        .with_epoch_mode(EpochMode::Require)
        .with_key(signer.key_id(), &signer.public_key_b64())?
        .with_fence_file(&journal)?;
    let broker = test_support::LocalNats::start().await;
    let decide = move |bytes: &str| {
        if writes(bytes, "running") {
            let _ = std::fs::remove_file(&journal);
        }
        Delivery::Deliver
    };
    let proxy = plain(CustodyProxy::start(broker.address().to_owned(), decide).await)?;
    let guest = plain(Guest::create())?;
    let envd = plain(NativeEnvd::start(guest.clone()).await)?;
    let observed = async {
        let custody = plain(proxy.client().await)?;
        let launch = Cancellable {
            exec: exec()?,
            ..Cancellable::new(&custody, &envd, &guest)?
        };
        launch
            .exec
            .configure_worker_command_launches(async_nats::jetstream::new(custody), Box::leak(Box::new(fence)))?;
        Unreleased::observe(&launch, &guest).await
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    observed?.assert_failed();
    Ok(())
}

/// The cancellation reads the bound record, then waits while the launch that stored it is withdrawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_waiting_for_a_withdrawn_launch_is_answered_at_once() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let (intended, intent) = std::sync::mpsc::channel::<()>();
    let decide = move |bytes: &str| {
        if writes(bytes, "bound") {
            return Delivery::LoseReply;
        }
        if bytes.contains(r#""cancel_requested":true"#) {
            // Only the first intent has a listener.
            let _ = intended.send(());
        }
        Delivery::Deliver
    };
    let proxy = plain(CustodyProxy::start(broker.address().to_owned(), decide).await)?;
    let withdrawing = Arc::new(tokio::sync::Notify::new());
    let (reached, intent) = (withdrawing.clone(), Mutex::new(Some(intent)));
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), move |_, request| {
            if is_launch(request) {
                return Ok(None);
            }
            let first = intent.lock().map_err(|_| "the intent is poisoned")?.take();
            if let Some(intent) = first {
                reached.notify_one();
                intent.recv_timeout(Duration::from_secs(20))?;
                // The cancellation has sent its intent; this lets it be stored before the launch is settled.
                std::thread::sleep(Duration::from_millis(500));
            }
            Ok(None)
        })
        .await,
    )?;
    let observed = async {
        let launch = Cancellable::new(&plain(proxy.client().await)?, &envd, &guest)?;
        let (launched, waited) = tokio::join!(launch.launch(), async {
            withdrawing.notified().await;
            launch.cancel().await
        });
        Ok::<_, Box<dyn std::error::Error>>((launched?, waited?, launch.cancel().await?))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (launched, waited, repeated) = observed?;
    assert!(matches!(launched, RunCommandResponse::Denied(_)), "{launched:?}");
    let nothing = CancelCommandLaunchResponse::Canceled { execution_id: None };
    assert_eq!((waited, repeated), (nothing.clone(), nothing));
    Ok(())
}

/// Whether the worker asks the guest to let a bound command start.
fn is_release(request: &Request) -> bool {
    !is_launch(request)
        && request
            .args()
            .iter()
            .any(|script| script.ends_with(": >\"$d/ready\"\n"))
}

/// The release never arrives, or arrives only once the launch was settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_whose_release_never_arrived_ends_as_failed() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let release = Arc::new(Mutex::new(None));
    let held = release.clone();
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), move |_, request| {
            if !is_release(request) {
                return Ok(None);
            }
            *held.lock().map_err(|_| "the held release is poisoned")? = Some(request.clone());
            Ok(Some(Reply::cut_short()))
        })
        .await,
    )?;
    let observed = async {
        let launch = Cancellable::new(&broker.client, &envd, &guest)?;
        let ended = Unreleased::observe(&launch, &guest).await?;
        let release = release
            .lock()
            .map_err(|_| "the held release is poisoned")?
            .take()
            .ok_or("the worker released nothing")?;
        plain(start(&guest, &release))?;
        Ok::<_, Box<dyn std::error::Error>>((ended, still_writes(&guest).await?))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (ended, writes) = observed?;
    ended.assert_failed();
    assert!(!writes, "a late release started the command");
    Ok(())
}

/// The command runs although its launch failed, so the record keeps saying so until a retry or a cancel finds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_whose_release_reply_was_lost_keeps_running_until_it_is_canceled() -> TestResult {
    let broker = test_support::LocalNats::start().await;
    let guest = plain(Guest::create())?;
    let envd = plain(
        NativeEnvd::start_with(guest.clone(), |guest, request| {
            if !is_release(request) {
                return Ok(None);
            }
            start(guest, request)?;
            Ok(Some(Reply::cut_short()))
        })
        .await,
    )?;
    let observed = async {
        let launch = Cancellable::new(&broker.client, &envd, &guest)?;
        let launched = launch.launch().await?;
        plain(await_effect(&guest))?;
        let survived = still_writes(&guest).await?;
        let retried = launch.launch().await?;
        let canceled = launch.cancel().await?;
        Ok::<_, Box<dyn std::error::Error>>((launched, survived, retried, canceled, still_writes(&guest).await?))
    }
    .await;
    envd.shutdown().await;
    plain(guest.cleanup())?;
    let (launched, survived, retried, canceled, writes) = observed?;
    assert!(matches!(launched, RunCommandResponse::Denied(_)), "{launched:?}");
    assert!(survived, "a command that may have started was stopped");
    let RunCommandResponse::Started(started) = retried else {
        return Err(format!("the retry did not find the command: {retried:?}").into());
    };
    assert_eq!(
        canceled,
        CancelCommandLaunchResponse::Canceled {
            execution_id: Some(started.execution_id)
        }
    );
    assert!(!writes, "the canceled command still runs");
    Ok(())
}
