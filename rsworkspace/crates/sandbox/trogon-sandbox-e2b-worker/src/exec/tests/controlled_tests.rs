use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use trogon_sandbox_contract::{
    CancelCommandLaunchRequest, CancelCommandLaunchResponse, CommandDeadline, CommandExecution, ExecutionId,
    LaunchCancellation, LaunchKey, LeaseError, LeaseId, ProviderKind, RunCommandRequest, SandboxUserName, StdinMode,
};
use trogon_sandbox_protocol::subjects;
use wiremock::matchers::{method, path};
use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};

use super::scripted_store_tests::{Fault, Op, ScriptedStore};
use super::{Script, TestResult, exited, fixture, mount_file, mount_script, owner, pid_and_exit, run_request};
use crate::LeaseSandbox;
use crate::exec::command_owner::CommandOwner;
use crate::exec::command_phase::CommandPhase;
use crate::exec::command_record::CommandRecord;
use crate::exec::constants::{
    KILL_SCRIPT, LAUNCH_SCRIPT, PROCESS_IDENTITY, RELEASE_SCRIPT, SETTLE_ABANDONED_PREPARING_SCRIPT,
    SETTLE_LOST_LAUNCH_SCRIPT,
};
use crate::exec::e2b_exec::E2bExec;
use crate::exec::execution::Execution;
use crate::exec::launch_fingerprint::LaunchFingerprint;
use crate::snapshots::{CapturedDeadline, CapturedExecution, ProcessIdentity};
use trogon_sandbox_protocol::MAX_CUSTODY_ATTEMPTS;

pub(super) struct Controlled {
    pub(super) server: MockServer,
    pub(super) exec: E2bExec,
    pub(super) sandbox: LeaseSandbox,
    pub(super) store: ScriptedStore,
    pub(super) owner: CommandOwner,
}

pub(super) async fn controlled() -> Result<Controlled, Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let (mut exec, sandbox) = fixture(&server)?;
    let store = ScriptedStore::default();
    exec.command_custody = Box::new(store.clone());
    Ok(Controlled {
        server,
        exec,
        sandbox,
        store,
        owner: owner("lease-1", "sbx1")?,
    })
}

impl Controlled {
    pub(super) async fn guest(&self) -> TestResult {
        mount_script(&self.server, LAUNCH_SCRIPT, pid_and_exit()?).await;
        mount_script(&self.server, RELEASE_SCRIPT, exited(0)?).await;
        mount_script(&self.server, PROCESS_IDENTITY, pid_and_exit()?).await;
        Ok(())
    }

    pub(super) fn cancel_request(&self, key: &str) -> Result<CancelCommandLaunchRequest, Box<dyn std::error::Error>> {
        Ok(CancelCommandLaunchRequest {
            lease_id: LeaseId::new("lease-1"),
            launch_key: LaunchKey::new(key)?,
        })
    }

    pub(super) fn seed(
        &self,
        key: &str,
        phase: CommandPhase,
        cancel_requested: bool,
        execution: bool,
    ) -> Result<CommandRecord, Box<dyn std::error::Error>> {
        let mut record = CommandRecord::reserved(
            self.owner.clone(),
            LaunchKey::new(key)?,
            LaunchFingerprint::of(&controlled_request(key)?)?,
        );
        record.phase = phase;
        record.cancel_requested = cancel_requested;
        if execution {
            record.execution = Some(captured(&record)?);
        }
        self.store.seed(record.clone());
        Ok(record)
    }
}

pub(super) fn controlled_request(key: &str) -> Result<RunCommandRequest, Box<dyn std::error::Error>> {
    Ok(RunCommandRequest {
        launch_key: Some(LaunchKey::new(key)?),
        require_launch_cancellation: LaunchCancellation::Required,
        execution: CommandExecution::Detached {
            stdin: StdinMode::Closed,
            deadline: CommandDeadline::Lease,
            process: None,
        },
        ..run_request(&["sleep", "60"])
    })
}

fn captured(record: &CommandRecord) -> Result<CapturedExecution, Box<dyn std::error::Error>> {
    Ok(CapturedExecution {
        execution_id: record
            .execution_id
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
        user: SandboxUserName::new("user")?,
        identity: ProcessIdentity { pid: 123, started: 456 },
        max_output_bytes: 1024,
        deadline: Some(CapturedDeadline::Lease),
    })
}

fn is_backend(result: &Result<ExecutionId, LeaseError>) -> bool {
    matches!(result, Err(LeaseError::Backend { .. }))
}

fn is_invalid(result: &Result<ExecutionId, LeaseError>) -> bool {
    matches!(result, Err(LeaseError::InvalidSpec { .. }))
}

fn pending(response: &CancelCommandLaunchResponse, fragment: &str) -> bool {
    matches!(response, CancelCommandLaunchResponse::Pending { message } if message.contains(fragment))
}

fn canceled_with_execution(response: &CancelCommandLaunchResponse) -> bool {
    matches!(
        response,
        CancelCommandLaunchResponse::Canceled { execution_id: Some(_) }
    )
}

#[tokio::test]
async fn a_keyed_launch_starts_replays_and_is_restored_by_a_new_worker() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    let request = controlled_request("key-1")?;
    let id = c.exec.start_controlled(&c.sandbox, &request, c.owner.clone()).await?;
    let stored = c
        .store
        .record(&c.owner, &LaunchKey::new("key-1")?)
        .ok_or("the record must exist")?;
    assert_eq!(stored.phase, CommandPhase::Running);
    let replay = c.exec.start_controlled(&c.sandbox, &request, c.owner.clone()).await?;
    assert_eq!(replay, id);

    let (mut successor, sandbox) = fixture(&c.server)?;
    successor.command_custody = Box::new(c.store.clone());
    let restored = successor.start_controlled(&sandbox, &request, c.owner.clone()).await?;
    assert_eq!(restored, id);
    assert!(successor.execution(&c.owner.lease_id, &id).await.is_some());
    Ok(())
}

#[tokio::test]
async fn a_keyed_launch_refuses_records_it_cannot_continue() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    let canceled = CommandRecord::canceled_before_start(c.owner.clone(), LaunchKey::new("canceled")?);
    c.store.seed(canceled);
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("canceled")?, c.owner.clone())
        .await;
    assert!(is_invalid(&result));

    c.seed("requested", CommandPhase::Reserved, true, false)?;
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("requested")?, c.owner.clone())
        .await;
    assert!(is_invalid(&result));

    c.seed("foreign", CommandPhase::Reserved, false, false)?;
    let other = RunCommandRequest {
        command: vec!["other".to_owned()],
        ..controlled_request("foreign")?
    };
    let result = c.exec.start_controlled(&c.sandbox, &other, c.owner.clone()).await;
    assert!(is_invalid(&result));

    c.seed("bound", CommandPhase::Bound, false, true)?;
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("bound")?, c.owner.clone())
        .await;
    assert!(is_backend(&result));

    c.seed("hollow", CommandPhase::Running, false, false)?;
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("hollow")?, c.owner.clone())
        .await;
    assert!(is_backend(&result));
    Ok(())
}

#[tokio::test]
async fn a_keyed_launch_retries_contended_custody_and_gives_up() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.store.script(Op::Create, [Fault::Conflict]);
    c.store.script(Op::Replace, [Fault::Conflict]);
    let started = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("retry")?, c.owner.clone())
        .await;
    assert!(started.is_ok());

    c.seed("contended", CommandPhase::Reserved, false, false)?;
    c.store
        .script(Op::Replace, (0..MAX_CUSTODY_ATTEMPTS).map(|_| Fault::Conflict));
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("contended")?, c.owner.clone())
        .await;
    assert!(is_backend(&result));
    Ok(())
}

#[tokio::test]
async fn a_launch_that_loses_custody_before_release_is_refused() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.store.script(
        Op::Load,
        [
            Fault::Pass,
            Fault::Rewrite(|record| record.phase = CommandPhase::Running),
        ],
    );
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("lost-bind")?, c.owner.clone())
        .await;
    assert!(is_backend(&result));

    c.store.script(Op::Replace, [Fault::Pass, Fault::Conflict]);
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("retried-bind")?, c.owner.clone())
        .await;
    assert!(result.is_ok());

    c.store.script(
        Op::Replace,
        std::iter::once(Fault::Pass).chain((0..MAX_CUSTODY_ATTEMPTS).map(|_| Fault::Conflict)),
    );
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("exhausted-bind")?, c.owner.clone())
        .await;
    assert!(is_backend(&result));

    c.store.script(Op::Replace, [Fault::Pass, Fault::Pass, Fault::Conflict]);
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request("lost-release")?, c.owner.clone())
        .await;
    assert!(is_backend(&result));
    Ok(())
}

#[tokio::test]
async fn cancellation_before_any_launch_settles_or_stays_pending() -> TestResult {
    let c = controlled().await?;
    let key = |name: &str| c.cancel_request(name);

    c.store.script(Op::Create, [Fault::Conflict]);
    let response = c.exec.cancel_controlled(&c.sandbox, &key("a")?, c.owner.clone()).await;
    assert_eq!(response, CancelCommandLaunchResponse::Canceled { execution_id: None });

    c.store.script(Op::Create, [Fault::Fail]);
    let response = c.exec.cancel_controlled(&c.sandbox, &key("b")?, c.owner.clone()).await;
    assert!(pending(&response, "intent"));

    c.store.script(Op::Load, [Fault::Fail]);
    let response = c.exec.cancel_controlled(&c.sandbox, &key("c")?, c.owner.clone()).await;
    assert!(pending(&response, "ownership"));

    c.seed("d", CommandPhase::Reserved, false, false)?;
    let response = c.exec.cancel_controlled(&c.sandbox, &key("d")?, c.owner.clone()).await;
    assert_eq!(response, CancelCommandLaunchResponse::Canceled { execution_id: None });

    c.seed("e", CommandPhase::Reserved, false, false)?;
    c.store.script(Op::Replace, [Fault::Conflict]);
    let response = c.exec.cancel_controlled(&c.sandbox, &key("e")?, c.owner.clone()).await;
    assert_eq!(response, CancelCommandLaunchResponse::Canceled { execution_id: None });

    c.seed("f", CommandPhase::Reserved, false, false)?;
    c.store.script(Op::Replace, [Fault::Fail]);
    let response = c.exec.cancel_controlled(&c.sandbox, &key("f")?, c.owner.clone()).await;
    assert!(pending(&response, "intent"));

    c.seed("g", CommandPhase::Reserved, false, false)?;
    c.store
        .script(Op::Replace, (0..MAX_CUSTODY_ATTEMPTS).map(|_| Fault::Conflict));
    let response = c.exec.cancel_controlled(&c.sandbox, &key("g")?, c.owner.clone()).await;
    assert!(pending(&response, "concurrently"));

    c.seed("h", CommandPhase::Preparing, false, false)?;
    let response = c.exec.cancel_controlled(&c.sandbox, &key("h")?, c.owner.clone()).await;
    assert!(pending(&response, "bootstrap"));
    Ok(())
}

async fn mount_absent(server: &MockServer) -> TestResult {
    mount_script(server, PROCESS_IDENTITY, exited(44)?).await;
    mount_file(server, "/exit", Some("0\n")).await;
    Ok(())
}

/// The process is seen running once, then gone with a recorded exit status.
async fn mount_running_once(server: &MockServer) -> TestResult {
    Mock::given(method("POST"))
        .and(path("/process.Process/Start"))
        .and(Script(PROCESS_IDENTITY))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(pid_and_exit()?))
        .up_to_n_times(1)
        .mount(server)
        .await;
    mount_absent(server).await
}

#[tokio::test]
async fn cancellation_kills_the_exact_process_and_settles_its_record() -> TestResult {
    let c = controlled().await?;
    mount_running_once(&c.server).await?;
    mount_script(&c.server, KILL_SCRIPT, exited(0)?).await;
    c.seed("run", CommandPhase::Running, false, true)?;
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("run")?, c.owner.clone())
        .await;
    assert!(canceled_with_execution(&response));
    let again = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("run")?, c.owner.clone())
        .await;
    assert!(canceled_with_execution(&again));
    Ok(())
}

#[tokio::test]
async fn cancellation_stays_pending_while_native_custody_is_unconfirmed() -> TestResult {
    let c = controlled().await?;
    c.seed("unknown", CommandPhase::Running, true, true)?;
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("unknown")?, c.owner.clone())
        .await;
    assert!(pending(&response, "identity"));

    mount_script(&c.server, PROCESS_IDENTITY, pid_and_exit()?).await;
    mount_script(&c.server, KILL_SCRIPT, exited(1)?).await;
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("unknown")?, c.owner.clone())
        .await;
    assert!(pending(&response, "remains unconfirmed"));

    c.server.reset().await;
    mount_script(&c.server, PROCESS_IDENTITY, pid_and_exit()?).await;
    mount_script(&c.server, KILL_SCRIPT, exited(0)?).await;
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("unknown")?, c.owner.clone())
        .await;
    assert!(pending(&response, "completion could not be confirmed"));
    Ok(())
}

#[tokio::test]
async fn cancellation_survives_a_contended_final_settlement() -> TestResult {
    let c = controlled().await?;
    mount_absent(&c.server).await?;
    c.seed("settle", CommandPhase::Running, true, true)?;
    c.store.script(Op::Replace, [Fault::Fail]);
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("settle")?, c.owner.clone())
        .await;
    assert!(pending(&response, "durably settled"));

    c.store.script(Op::Replace, [Fault::Conflict]);
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("settle")?, c.owner.clone())
        .await;
    assert!(canceled_with_execution(&response));

    c.seed("vanish", CommandPhase::Running, true, true)?;
    c.store.script(Op::Replace, [Fault::Conflict]);
    c.store.script(Op::Load, [Fault::Pass, Fault::Fail]);
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("vanish")?, c.owner.clone())
        .await;
    assert!(pending(&response, "became unavailable"));

    c.seed("settled-elsewhere", CommandPhase::Running, true, true)?;
    c.store.script(Op::Replace, [Fault::Conflict]);
    c.store.script(
        Op::Load,
        [
            Fault::Pass,
            Fault::Rewrite(|record| record.phase = CommandPhase::Canceled),
        ],
    );
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("settled-elsewhere")?, c.owner.clone())
        .await;
    assert!(canceled_with_execution(&response));

    c.seed("unbound", CommandPhase::Running, true, true)?;
    c.store.script(Op::Replace, [Fault::Conflict]);
    c.store.script(
        Op::Load,
        [Fault::Pass, Fault::Rewrite(|record| record.execution = None)],
    );
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("unbound")?, c.owner.clone())
        .await;
    assert!(pending(&response, "bootstrap"));

    c.seed("churn", CommandPhase::Running, true, true)?;
    c.store
        .script(Op::Replace, (0..MAX_CUSTODY_ATTEMPTS).map(|_| Fault::Conflict));
    let response = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request("churn")?, c.owner.clone())
        .await;
    assert!(pending(&response, "concurrently"));
    Ok(())
}

#[tokio::test]
async fn a_cancellation_scoped_to_another_request_is_denied() -> TestResult {
    let c = controlled().await?;
    let request = c.cancel_request("scoped")?;
    let subject = subjects::provider_cancel_command_launch(ProviderKind::E2b, &request.lease_id);
    let (scope, payload) = super::command_scope_tests::signed(&request, &request.lease_id, &subject)?;
    let other = c.cancel_request("elsewhere")?;
    let response = c
        .exec
        .handle_cancel_command_launch_with_scope(&c.sandbox, &other, &scope, &payload)
        .await;
    assert!(matches!(response, CancelCommandLaunchResponse::Denied(_)));
    let response = c
        .exec
        .handle_cancel_command_launch_with_scope(&c.sandbox, &request, &scope, &payload)
        .await;
    assert_eq!(response, CancelCommandLaunchResponse::Canceled { execution_id: None });
    Ok(())
}

const FAILED_KEY: &str = "failed";

impl Controlled {
    /// A launcher that fails, and a settling script that answers with `settled`.
    async fn failing_guest(&self, settled: Vec<u8>) -> TestResult {
        mount_script(&self.server, LAUNCH_SCRIPT, exited(1)?).await;
        mount_script(&self.server, SETTLE_LOST_LAUNCH_SCRIPT, settled).await;
        Ok(())
    }

    async fn launch_failed(&self) -> Result<LeaseError, Box<dyn std::error::Error>> {
        self.exec
            .start_controlled(&self.sandbox, &controlled_request(FAILED_KEY)?, self.owner.clone())
            .await
            .err()
            .ok_or_else(|| "the launch must fail".into())
    }

    async fn cancel_failed(&self) -> Result<CancelCommandLaunchResponse, Box<dyn std::error::Error>> {
        Ok(self
            .exec
            .cancel_controlled(&self.sandbox, &self.cancel_request(FAILED_KEY)?, self.owner.clone())
            .await)
    }

    fn failed_phase(&self) -> Result<CommandPhase, Box<dyn std::error::Error>> {
        Ok(self
            .store
            .record(&self.owner, &LaunchKey::new(FAILED_KEY)?)
            .ok_or("the record must exist")?
            .phase)
    }

    async fn launches(&self) -> Result<usize, Box<dyn std::error::Error>> {
        let requests = self
            .server
            .received_requests()
            .await
            .ok_or("requests are not recorded")?;
        Ok(requests
            .iter()
            .filter(|request| Script(LAUNCH_SCRIPT).matches(request))
            .count())
    }
}

fn says(error: &LeaseError, fragment: &str) -> bool {
    matches!(error, LeaseError::Backend { message } if message.contains(fragment))
}

#[tokio::test]
async fn a_launch_that_left_nothing_is_retried_and_canceled_with_a_definite_answer() -> TestResult {
    let c = controlled().await?;
    c.failing_guest(exited(0)?).await?;
    assert!(says(&c.launch_failed().await?, "bootstrap failed"));
    let retried = c.launch_failed().await?;
    assert!(says(&retried, "failed before its command started"), "{retried:?}");
    assert_eq!(c.launches().await?, 1);

    let nothing = CancelCommandLaunchResponse::Canceled { execution_id: None };
    assert_eq!(c.cancel_failed().await?, nothing);
    assert_eq!(c.cancel_failed().await?, nothing);
    let retried = c.launch_failed().await?;
    assert!(matches!(retried, LeaseError::InvalidSpec { .. }), "{retried:?}");
    assert_eq!(c.launches().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_refused_launcher_left_nothing_to_settle() -> TestResult {
    let c = controlled().await?;
    Mock::given(method("POST"))
        .and(Script(LAUNCH_SCRIPT))
        .respond_with(ResponseTemplate::new(429))
        .mount(&c.server)
        .await;
    assert!(says(&c.launch_failed().await?, "rate limit"));
    assert_eq!(
        c.cancel_failed().await?,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    Ok(())
}

#[tokio::test]
async fn a_launch_that_may_have_left_something_stays_pending() -> TestResult {
    // The settling script could not prove the process stopped, or could not finish its work.
    for settled in [pid_and_exit()?, exited(1)?] {
        let c = controlled().await?;
        c.failing_guest(settled).await?;
        c.launch_failed().await?;
        assert_eq!(c.failed_phase()?, CommandPhase::Preparing);
        assert!(says(&c.launch_failed().await?, "pending its original native bootstrap"));
        assert!(pending(&c.cancel_failed().await?, "bootstrap"));
    }
    Ok(())
}

/// The cancellation finds the launch still preparing, and the launch settles before it can answer again.
#[tokio::test]
async fn a_cancel_during_the_settlement_of_a_failed_launch_is_kept() -> TestResult {
    let c = controlled().await?;
    mount_script(&c.server, LAUNCH_SCRIPT, exited(1)?).await;
    let cancel_server = MockServer::start().await;
    mount_script(&cancel_server, SETTLE_ABANDONED_PREPARING_SCRIPT, exited(1)?).await;
    let (mut canceler, sandbox) = fixture(&cancel_server)?;
    canceler.command_custody = Box::new(c.store.clone());
    let (request, owner, reply) = (c.cancel_request(FAILED_KEY)?, c.owner.clone(), exited(0)?);
    let (reached, reached_rx) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let reached = Mutex::new(Some(reached));
    let released = Mutex::new(released);
    Mock::given(method("POST"))
        .and(Script(SETTLE_LOST_LAUNCH_SCRIPT))
        .respond_with(move |_: &Request| {
            if let Some(reached) = reached.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = reached.send(());
            }
            let _ = released
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv_timeout(Duration::from_secs(20));
            ResponseTemplate::new(200).set_body_bytes(reply.clone())
        })
        .mount(&c.server)
        .await;
    let launch = c.launch_failed();
    let cancel = async move {
        reached_rx.await.ok();
        let answer = canceler.cancel_controlled(&sandbox, &request, owner.clone()).await;
        drop(release);
        answer
    };
    let (launch_result, during) = tokio::join!(launch, cancel);
    launch_result?;
    assert!(pending(&during, "bootstrap"), "{during:?}");
    assert_eq!(c.failed_phase()?, CommandPhase::Canceled);
    assert_eq!(
        c.cancel_failed().await?,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    Ok(())
}

/// Each side reads the record, and the other side writes it before the first one can.
#[tokio::test]
async fn a_cancel_and_a_failed_launch_never_overwrite_each_other() -> TestResult {
    let c = controlled().await?;
    c.failing_guest(exited(0)?).await?;
    c.store.script(
        Op::Replace,
        [Fault::Pass, Fault::Rewrite(|record| record.cancel_requested = true)],
    );
    c.launch_failed().await?;
    assert_eq!(c.failed_phase()?, CommandPhase::Canceled);

    let c = controlled().await?;
    c.seed(FAILED_KEY, CommandPhase::Preparing, false, false)?;
    c.store.script(
        Op::Replace,
        [Fault::Rewrite(|record| record.phase = CommandPhase::Failed)],
    );
    assert_eq!(
        c.cancel_failed().await?,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_launch_that_cannot_be_recorded_stays_pending() -> TestResult {
    let mut contended = vec![Fault::Pass];
    contended.extend((0..MAX_CUSTODY_ATTEMPTS).map(|_| Fault::Conflict));
    // The faults of the store's writes, then those of its reads.
    for (replaces, loads) in [
        (vec![Fault::Pass, Fault::Fail], vec![]),
        (contended, vec![]),
        (vec![Fault::Pass, Fault::Conflict], vec![Fault::Pass, Fault::Fail]),
    ] {
        let c = controlled().await?;
        c.failing_guest(exited(0)?).await?;
        c.store.script(Op::Replace, replaces);
        c.store.script(Op::Load, loads);
        assert!(says(&c.launch_failed().await?, "bootstrap failed"));
        assert_eq!(c.failed_phase()?, CommandPhase::Preparing);
        assert!(pending(&c.cancel_failed().await?, "bootstrap"));
    }
    Ok(())
}

impl Controlled {
    /// A launcher whose runner waits for its release, and a settling script that answers with `settled`.
    async fn unbound_guest(&self, settled: Vec<u8>) -> TestResult {
        mount_script(&self.server, LAUNCH_SCRIPT, pid_and_exit()?).await;
        mount_script(&self.server, SETTLE_LOST_LAUNCH_SCRIPT, settled).await;
        Ok(())
    }
}

#[tokio::test]
async fn a_launch_that_could_not_be_bound_is_withdrawn_and_ends_as_failed() -> TestResult {
    let mut contended = vec![Fault::Pass];
    contended.extend((0..MAX_CUSTODY_ATTEMPTS).map(|_| Fault::Conflict));
    // The bind was stored, and only its reply was lost.
    let stored = Fault::Rewrite(|record| {
        record.phase = CommandPhase::Bound;
        record.execution = captured(record).ok();
    });
    // The faults of the store's writes, then those of its reads.
    for (replaces, loads) in [
        (vec![], vec![Fault::Pass, Fault::Fail]),
        (vec![Fault::Pass, Fault::Fail], vec![]),
        (contended, vec![]),
        (vec![Fault::Pass, stored], vec![]),
    ] {
        let c = controlled().await?;
        c.unbound_guest(exited(0)?).await?;
        c.store.script(Op::Replace, replaces);
        c.store.script(Op::Load, loads);
        c.launch_failed().await?;
        assert_eq!(c.failed_phase()?, CommandPhase::Failed);
        assert!(says(&c.launch_failed().await?, "failed before its command started"));
        assert_eq!(c.launches().await?, 1);
        assert_eq!(
            c.cancel_failed().await?,
            CancelCommandLaunchResponse::Canceled { execution_id: None }
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_cancel_before_an_unbound_launch_ends_is_kept() -> TestResult {
    let c = controlled().await?;
    c.unbound_guest(exited(0)?).await?;
    c.store.script(
        Op::Replace,
        [
            Fault::Pass,
            Fault::Fail,
            Fault::Rewrite(|record| record.cancel_requested = true),
        ],
    );
    c.launch_failed().await?;
    assert_eq!(c.failed_phase()?, CommandPhase::Canceled);
    Ok(())
}

#[tokio::test]
async fn an_unbound_launch_that_is_not_proven_gone_or_recorded_stays_pending() -> TestResult {
    // The process is still there, the settling script could not finish, or the record cannot be written.
    for (settled, replaces) in [
        (pid_and_exit()?, vec![Fault::Pass, Fault::Fail]),
        (exited(1)?, vec![Fault::Pass, Fault::Fail]),
        (exited(0)?, vec![Fault::Pass, Fault::Fail, Fault::Fail]),
    ] {
        let c = controlled().await?;
        c.unbound_guest(settled).await?;
        c.store.script(Op::Replace, replaces);
        c.launch_failed().await?;
        assert_eq!(c.failed_phase()?, CommandPhase::Preparing);
        assert!(pending(&c.cancel_failed().await?, "bootstrap"));
    }
    Ok(())
}

/// Nothing is released until the record says that the command runs.
#[tokio::test]
async fn a_bound_launch_that_could_not_be_released_ends_as_failed() -> TestResult {
    // The running record was stored, and only its reply was lost.
    let stored = Fault::Rewrite(|record| record.phase = CommandPhase::Running);
    for refused in [Fault::Fail, Fault::Conflict, stored] {
        let c = controlled().await?;
        c.unbound_guest(exited(0)?).await?;
        c.store.script(Op::Replace, [Fault::Pass, Fault::Pass, refused]);
        c.launch_failed().await?;
        assert_eq!(c.failed_phase()?, CommandPhase::Failed);
        assert_eq!(
            c.cancel_failed().await?,
            CancelCommandLaunchResponse::Canceled { execution_id: None }
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_launch_whose_release_failed_ends_as_failed_only_once_it_is_proven_withheld() -> TestResult {
    // The settling script stopped the runner, found the command released, or could not finish its work.
    for (settled, phase) in [
        (exited(0)?, CommandPhase::Failed),
        (pid_and_exit()?, CommandPhase::Running),
        (exited(1)?, CommandPhase::Running),
    ] {
        let c = controlled().await?;
        c.unbound_guest(settled).await?;
        mount_script(&c.server, RELEASE_SCRIPT, exited(1)?).await;
        c.launch_failed().await?;
        assert_eq!(c.failed_phase()?, phase);
    }
    Ok(())
}

/// The cancellation ended the record on its own, after it found the process gone.
#[tokio::test]
async fn a_failed_launch_leaves_a_canceled_record_alone() -> TestResult {
    let c = controlled().await?;
    c.unbound_guest(exited(0)?).await?;
    let canceled = Fault::Rewrite(|record| {
        record.phase = CommandPhase::Canceled;
        record.cancel_requested = true;
    });
    c.store.script(Op::Replace, [Fault::Pass, Fault::Pass, canceled]);
    c.launch_failed().await?;
    let record = c
        .store
        .record(&c.owner, &LaunchKey::new(FAILED_KEY)?)
        .ok_or("the record must exist")?;
    assert_eq!(record.phase, CommandPhase::Canceled);
    assert!(record.execution.is_some(), "the canceled record was written again");
    Ok(())
}

/// A withdrawn runner is gone with its directory, so there is no exit status to find.
#[tokio::test]
async fn cancellation_settles_a_process_proven_gone_without_an_exit_status() -> TestResult {
    for phase in [CommandPhase::Bound, CommandPhase::Running] {
        let c = controlled().await?;
        mount_script(&c.server, PROCESS_IDENTITY, exited(44)?).await;
        mount_file(&c.server, "/exit", None).await;
        c.seed(FAILED_KEY, phase, false, true)?;
        assert!(canceled_with_execution(&c.cancel_failed().await?));
        assert_eq!(c.failed_phase()?, CommandPhase::Canceled);
    }
    Ok(())
}

/// The preparing write was stored without its reply, so this launcher alone ends the record it moved to preparing.
#[tokio::test]
async fn a_launch_whose_preparing_write_lost_its_reply_ends_as_failed() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.store.script(Op::Replace, [Fault::LoseReply]);
    let failed = c.launch_failed().await?;
    assert!(says(&failed, "lost its reply"), "{failed:?}");
    assert_eq!(c.failed_phase()?, CommandPhase::Failed);
    assert_eq!(c.launches().await?, 0);
    let retried = c.launch_failed().await?;
    assert!(says(&retried, "failed before its command started"), "{retried:?}");
    assert_eq!(
        c.cancel_failed().await?,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    assert_eq!(c.launches().await?, 0);
    Ok(())
}

/// A cancellation reached the preparing record before the launcher could end it, so its intent wins.
#[tokio::test]
async fn a_cancel_that_reached_the_preparing_record_first_ends_the_launch_as_canceled() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.store.script(Op::Replace, [Fault::LoseReply]);
    c.store.script(
        Op::Load,
        [Fault::Pass, Fault::Rewrite(|record| record.cancel_requested = true)],
    );
    assert!(says(&c.launch_failed().await?, "lost its reply"));
    assert_eq!(c.failed_phase()?, CommandPhase::Canceled);
    assert_eq!(
        c.cancel_failed().await?,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    let retried = c.launch_failed().await?;
    assert!(matches!(retried, LeaseError::InvalidSpec { .. }), "{retried:?}");
    assert_eq!(c.launches().await?, 0);
    Ok(())
}

/// A preparing record that cannot be ended stays pending for both a retry and a cancellation.
#[tokio::test]
async fn a_preparing_write_that_lost_its_reply_and_cannot_be_recorded_stays_pending() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.store.script(Op::Replace, [Fault::LoseReply, Fault::Fail]);
    let failed = c.launch_failed().await?;
    assert!(says(&failed, "durable authority"), "{failed:?}");
    assert_eq!(c.failed_phase()?, CommandPhase::Preparing);
    assert!(says(&c.launch_failed().await?, "pending its original native bootstrap"));
    assert!(pending(&c.cancel_failed().await?, "bootstrap"));
    assert_eq!(c.launches().await?, 0);
    Ok(())
}

/// Another launcher moved the reservation to preparing while this launcher's own write failed, so the preparing record
/// it finds belongs to that launcher and is left alone.
#[tokio::test]
async fn a_launcher_never_settles_a_preparing_record_it_did_not_write() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    let seeded = c.seed(FAILED_KEY, CommandPhase::Reserved, false, false)?;
    c.store.script(Op::Replace, [Fault::Fail]);
    c.store.script(
        Op::Load,
        [
            Fault::Pass,
            Fault::Rewrite(|record| {
                record.phase = CommandPhase::Preparing;
                record.execution_id = Some(Execution::fresh_id());
            }),
        ],
    );
    let result = c.launch_failed().await?;
    assert!(says(&result, "pending its original native bootstrap"), "{result:?}");
    let record = c
        .store
        .record(&c.owner, &LaunchKey::new(FAILED_KEY)?)
        .ok_or("the record must exist")?;
    assert_eq!(record.phase, CommandPhase::Preparing);
    assert!(record.execution.is_none());
    assert_ne!(
        record.execution_id, seeded.execution_id,
        "the foreign preparing record was rewritten"
    );
    assert_eq!(c.launches().await?, 0);
    Ok(())
}

/// A preparing write that was in flight while the launcher read the record again, and landed only then, still carries
/// this launcher's identity and is ended by it.
#[tokio::test]
async fn a_preparing_write_that_lands_after_its_error_is_still_ended() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.seed(FAILED_KEY, CommandPhase::Reserved, false, false)?;
    c.store.script(Op::Replace, [Fault::Delay, Fault::Fail]);
    c.store.script(Op::Load, [Fault::Pass, Fault::Pass, Fault::Arrive]);
    let failed = c.launch_failed().await?;
    assert!(says(&failed, "lost its reply"), "{failed:?}");
    assert_eq!(c.failed_phase()?, CommandPhase::Failed);
    assert!(says(&c.launch_failed().await?, "failed before its command started"));
    assert_eq!(
        c.cancel_failed().await?,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    assert_eq!(c.launches().await?, 0);
    Ok(())
}

/// A preparing write whose reply is lost on the last custody attempt is still ended by the launcher that made it.
#[tokio::test]
async fn a_preparing_write_that_loses_its_reply_on_the_last_attempt_is_still_ended() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.store.script(
        Op::Replace,
        (0..MAX_CUSTODY_ATTEMPTS - 1)
            .map(|_| Fault::Fail)
            .chain(std::iter::once(Fault::LoseReply)),
    );
    let failed = c.launch_failed().await?;
    assert!(says(&failed, "lost its reply"), "{failed:?}");
    assert_eq!(c.failed_phase()?, CommandPhase::Failed);
    assert!(says(&c.launch_failed().await?, "failed before its command started"));
    assert_eq!(
        c.cancel_failed().await?,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    assert_eq!(c.launches().await?, 0);
    Ok(())
}

/// A second launcher that finds the preparing record of a launcher whose lost reply could not be ended leaves it alone.
#[tokio::test]
async fn a_second_launcher_leaves_a_preparing_record_it_found_alone() -> TestResult {
    let c = controlled().await?;
    c.guest().await?;
    c.store.script(Op::Replace, [Fault::LoseReply, Fault::Fail]);
    let failed = c.launch_failed().await?;
    assert!(says(&failed, "durable authority"), "{failed:?}");
    let record = c
        .store
        .record(&c.owner, &LaunchKey::new(FAILED_KEY)?)
        .ok_or("the record must exist")?;
    assert_eq!(record.phase, CommandPhase::Preparing);
    let (mut successor, sandbox) = fixture(&c.server)?;
    successor.command_custody = Box::new(c.store.clone());
    let result = successor
        .start_controlled(&sandbox, &controlled_request(FAILED_KEY)?, c.owner.clone())
        .await;
    assert!(
        matches!(&result, Err(error) if says(error, "pending its original native bootstrap")),
        "{result:?}"
    );
    let after = c
        .store
        .record(&c.owner, &LaunchKey::new(FAILED_KEY)?)
        .ok_or("the record must exist")?;
    assert_eq!(after.phase, CommandPhase::Preparing);
    assert_eq!(after.execution_id, record.execution_id);
    assert!(pending(&c.cancel_failed().await?, "bootstrap"));
    assert_eq!(c.launches().await?, 0);
    Ok(())
}
