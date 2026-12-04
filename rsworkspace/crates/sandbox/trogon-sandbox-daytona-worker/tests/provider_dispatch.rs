//! Targeted dispatch: each attempt is kept in the dispatch ledger, so a repeat gets its first receipt, a cleanup is
//! confirmed only once the sandbox is gone, and a cleanup that failed can be retried until it is.

mod support;

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;
use support::*;
use tempfile::TempDir;
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseAttemptIdentity, LeaseEpoch, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse,
    ProviderDispatchPayload, TenantId, WorkerAuthorityRequest, WorkerAuthorityResponse, WorkerId,
};
use trogon_sandbox_daytona_worker::{DaytonaDispatchError, DaytonaWorkerProvider};
use trogon_sandbox_protocol::{AttemptLedger, AuthorityConfig, AuthorityMode, AuthorityOracle, OracleError};

const WORKER: &str = "daytona-worker-1";

struct Rig {
    fake: Fake,
    provider: DaytonaWorkerProvider,
    directory: TempDir,
}

fn ledger(directory: &Path) -> Result<Arc<AttemptLedger>, Boxed> {
    open_ledger(&directory.join("ledger.sqlite3"), WORKER)
}

impl Rig {
    async fn start() -> Result<Self, Boxed> {
        let fake = Fake::with_sandbox().await?;
        let directory = tempfile::tempdir()?;
        let provider = fake.provider()?;
        provider.configure_dispatch_ledger(ledger(directory.path())?)?;
        Ok(Self {
            fake,
            provider,
            directory,
        })
    }

    /// The same worker after a restart: a new provider on the ledger the last one kept, which adopts what it can.
    async fn restarted(self) -> Result<Self, Boxed> {
        let provider = self.fake.provider()?;
        drop(self.provider);
        provider.configure_dispatch_ledger(ledger(self.directory.path())?)?;
        within(provider.recover_dispatch()).await??;
        Ok(Self { provider, ..self })
    }

    /// Answers the lookup of `SANDBOX` with `status` and `body`.
    fn sandbox_lookup(&self, status: u16, body: serde_json::Value) {
        self.fake.json("GET", &sandbox_route(), status, body);
    }

    fn creates(&self) -> usize {
        self.fake.count("POST", "/sandbox")
    }

    fn deletes(&self) -> usize {
        self.fake.count("DELETE", &sandbox_route())
    }
}

fn dispatch(lease: &str, attempt: &str) -> Result<ProviderDispatchPayload, Boxed> {
    targeted_dispatch(lease, WORKER, attempt)
}

fn cleanup(lease: &str, attempt: &str) -> Result<ProviderCleanupRequest, Boxed> {
    targeted_cleanup(lease, WORKER, attempt)
}

fn cleaned(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Cleaned { .. })
}

#[tokio::test]
async fn a_targeted_dispatch_receipt_names_the_worker_attempt_and_epoch() -> TestResult {
    let rig = Rig::start().await?;

    let receipt = within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;

    assert_eq!(receipt.sandbox_id.as_str(), SANDBOX);
    assert_eq!(receipt.worker_id, Some(WorkerId::new(WORKER)?));
    assert_eq!(receipt.attempt_id, Some(DispatchAttemptId::new("attempt-a")?));
    assert_eq!(receipt.epoch, Some(LeaseEpoch::new(1)?));
    assert_eq!(rig.provider.active_lease_count().await, 1);
    Ok(())
}

#[tokio::test]
async fn a_repeated_attempt_returns_the_first_receipt_without_a_second_sandbox() -> TestResult {
    let rig = Rig::start().await?;
    let payload = dispatch("l1", "attempt-a")?;

    let first = within(rig.provider.lease_dispatch(&payload)).await??;
    let second = within(rig.provider.lease_dispatch(&payload)).await??;

    assert_eq!(first, second);
    assert_eq!(rig.creates(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_deletes_the_sandbox_once_and_a_repeat_is_confirmed_without_deleting() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;

    let first = within(rig.provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;
    let again = within(rig.provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

    assert!(cleaned(&first), "{first:?}");
    assert!(cleaned(&again), "{again:?}");
    assert_eq!(rig.deletes(), 1);
    assert_eq!(rig.provider.active_lease_count().await, 0);
    Ok(())
}

/// The broker keeps a targeted lease as cancelling and retries its cleanup until the worker confirms it, so a failed
/// delete is reported, keeps the sandbox, and succeeds on the next cleanup.
#[tokio::test]
async fn a_failed_cleanup_is_reported_and_a_retry_deletes_the_sandbox() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;
    rig.fake.script(
        "DELETE",
        &sandbox_route(),
        vec![
            Reply::json(500, json!({"message": "boom"})),
            Reply::json(200, json!({})),
        ],
    );

    let failed = within(rig.provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;
    assert!(matches!(failed, ProviderCleanupResponse::Failed { .. }), "{failed:?}");
    assert_eq!(rig.provider.active_lease_count().await, 1, "the sandbox is still held");

    let retried = within(rig.provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;
    assert!(cleaned(&retried), "{retried:?}");
    assert_eq!(rig.deletes(), 2);
    assert_eq!(rig.provider.active_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_after_its_cleanup_is_refused_without_a_sandbox() -> TestResult {
    let rig = Rig::start().await?;
    let payload = dispatch("l1", "attempt-a")?;
    within(rig.provider.lease_dispatch(&payload)).await??;
    within(rig.provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

    let again = within(rig.provider.lease_dispatch(&payload)).await?;

    assert!(matches!(again, Err(DaytonaDispatchError::Ledger(_))), "{again:?}");
    assert_eq!(rig.creates(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_after_a_restart_deletes_the_sandbox_the_receipt_names() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;
    let rig = rig.restarted().await?;
    // The restart lost the worker's own record of the lease, but its sandbox still takes a capacity slot.
    assert_eq!(rig.provider.active_lease_count().await, 1);

    let response = within(rig.provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deletes(), 1);
    assert_eq!(rig.provider.active_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_for_another_worker_or_without_an_attempt_is_refused() -> TestResult {
    let rig = Rig::start().await?;
    let mut foreign = dispatch("l1", "attempt-a")?;
    if let Some(target) = foreign.target.as_mut() {
        target.worker_id = WorkerId::new("someone-else")?;
    }
    let mut untargeted = dispatch("l2", "attempt-b")?;
    untargeted.target = None;

    let foreign = within(rig.provider.lease_dispatch(&foreign)).await?;
    let untargeted = within(rig.provider.lease_dispatch(&untargeted)).await?;

    assert!(
        matches!(foreign, Err(DaytonaDispatchError::TargetMismatch)),
        "{foreign:?}"
    );
    assert!(
        matches!(untargeted, Err(DaytonaDispatchError::Untargeted)),
        "{untargeted:?}"
    );
    assert_eq!(rig.creates(), 0);
    Ok(())
}

#[tokio::test]
async fn a_worker_without_a_ledger_takes_no_targeted_dispatch_or_cleanup() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let provider = fake.provider()?;

    let dispatched = within(provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await?;
    let cleaned_up = within(provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

    assert!(
        matches!(dispatched, Err(DaytonaDispatchError::NotConfigured)),
        "{dispatched:?}"
    );
    assert!(
        matches!(cleaned_up, ProviderCleanupResponse::Failed { .. }),
        "{cleaned_up:?}"
    );
    assert!(provider.dispatch_ledger().is_none());
    Ok(())
}

#[tokio::test]
async fn a_second_ledger_is_refused() -> TestResult {
    let rig = Rig::start().await?;
    let other = tempfile::tempdir()?;

    let second = rig.provider.configure_dispatch_ledger(ledger(other.path())?);

    assert!(
        matches!(second, Err(DaytonaDispatchError::AlreadyConfigured)),
        "{second:?}"
    );
    Ok(())
}

/// Cleans up `request` signed for `tenant`, recording the lease each retire hook ran for and how many deletes the
/// sandbox had seen by then.
async fn cleanup_retiring(
    rig: &Rig,
    request: &ProviderCleanupRequest,
    tenant: &str,
) -> Result<(ProviderCleanupResponse, Vec<(LeaseId, usize)>), Boxed> {
    let retired = Mutex::new(Vec::new());
    let tenant = TenantId::new(tenant)?;
    let response = within(
        rig.provider
            .cleanup_dispatch_retiring(request, Some(&tenant), |lease| async {
                let deletes = rig.deletes();
                retired
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((lease, deletes));
            }),
    )
    .await?;
    Ok((response, retired.into_inner().unwrap_or_else(PoisonError::into_inner)))
}

/// A cleanup signed for another tenant is refused by the ledger, so the lease's terminals are never ended and its
/// sandbox stays.
#[tokio::test]
async fn a_refused_cleanup_never_retires_the_lease() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;

    let (response, retired) = cleanup_retiring(&rig, &cleanup("l1", "attempt-a")?, "another-tenant").await?;

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert!(retired.is_empty(), "{retired:?}");
    assert_eq!(rig.deletes(), 0);
    assert_eq!(rig.provider.active_lease_count().await, 1);
    Ok(())
}

/// An accepted cleanup retires the lease before its sandbox is deleted, so a client gets its terminal's exit before
/// the sandbox goes.
#[tokio::test]
async fn an_accepted_cleanup_retires_the_lease_before_deleting_its_sandbox() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;

    let (response, retired) = cleanup_retiring(&rig, &cleanup("l1", "attempt-a")?, "t").await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(retired, vec![(LeaseId::new("l1"), 0)]);
    assert_eq!(rig.deletes(), 1);
    Ok(())
}

/// A broker that records every attempt reported lost and answers each check with nothing owned.
#[derive(Default)]
struct RecordingBroker(Mutex<Vec<LeaseAttemptIdentity>>);

#[async_trait::async_trait]
impl AuthorityOracle for RecordingBroker {
    async fn owned(&self, request: &WorkerAuthorityRequest) -> Result<WorkerAuthorityResponse, OracleError> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(request.lost.iter().cloned());
        Ok(WorkerAuthorityResponse::default())
    }
}

/// The attempts `provider` reports lost on one authority check.
async fn reported_lost(provider: &Arc<DaytonaWorkerProvider>) -> Result<Vec<LeaseAttemptIdentity>, Boxed> {
    let broker = Arc::new(RecordingBroker::default());
    let mut guard = provider.authority_guard(
        AuthorityConfig::new(AuthorityMode::Off),
        WorkerId::new(WORKER)?,
        broker.clone(),
    );
    guard.tick().await;
    Ok(broker.0.lock().unwrap_or_else(PoisonError::into_inner).clone())
}

/// A restarted worker, with the fake it talks to and the directory that keeps its ledger.
type Restarted = (Fake, Arc<DaytonaWorkerProvider>, TempDir);

/// The worker after a restart that found `SANDBOX`, the sandbox of `l1`'s attempt `attempt-a`, answering its lookup
/// with `status` and `body`.
async fn restarted_finding(status: u16, body: serde_json::Value) -> Result<Restarted, Boxed> {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;
    rig.sandbox_lookup(status, body);
    let rig = rig.restarted().await?;
    Ok((rig.fake, Arc::new(rig.provider), rig.directory))
}

fn lease() -> LeaseId {
    LeaseId::new("l1")
}

#[tokio::test]
async fn a_restarted_worker_adopts_the_sandbox_its_receipt_names_and_keeps_serving_the_lease() -> TestResult {
    let (fake, provider, _ledger) = restarted_finding(200, labelled_record("started", "l1", "attempt-a")).await?;

    let reported = reported_lost(&provider).await?;
    let served = provider.sandbox_for_lease(&lease()).await;

    assert!(reported.is_empty(), "{reported:?}");
    assert_eq!(served.map(|sandbox| sandbox.id), Some(SANDBOX.to_owned()));
    let response = within(provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;
    assert!(cleaned(&response), "{response:?}");
    assert_eq!(fake.count("DELETE", &sandbox_route()), 1);
    assert!(provider.sandbox_for_lease(&lease()).await.is_none());
    Ok(())
}

#[tokio::test]
async fn a_restarted_worker_adopts_a_stopped_sandbox_so_a_paused_lease_survives() -> TestResult {
    let (_fake, provider, _ledger) = restarted_finding(200, labelled_record("stopped", "l1", "attempt-a")).await?;

    let served = provider.sandbox_for_lease(&lease()).await;

    assert_eq!(served.map(|sandbox| sandbox.id), Some(SANDBOX.to_owned()));
    Ok(())
}

/// The record of `l1`'s sandbox in `state`, whose deletion Daytona accepted but has not finished.
fn deleting_record(state: &str) -> serde_json::Value {
    let mut record = labelled_record(state, "l1", "attempt-a");
    record["desiredState"] = json!("destroyed");
    record
}

#[tokio::test]
async fn a_restarted_worker_reports_the_attempt_whose_sandbox_is_gone() -> TestResult {
    for (status, body) in [
        (404, json!({"message": "not found"})),
        (200, labelled_record("destroyed", "l1", "attempt-a")),
    ] {
        let (fake, provider, _ledger) = restarted_finding(status, body.clone()).await?;

        let reported = reported_lost(&provider).await?;
        let response = within(provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

        assert_eq!(reported, vec![cleanup("l1", "attempt-a")?.identity], "{body}");
        assert!(provider.sandbox_for_lease(&lease()).await.is_none(), "{body}");
        assert!(cleaned(&response), "{body}: {response:?}");
        // The sandbox was recorded gone, so its release deletes nothing.
        assert_eq!(fake.count("DELETE", &sandbox_route()), 0, "{body}");
    }
    Ok(())
}

#[tokio::test]
async fn a_restarted_worker_reports_a_sandbox_it_cannot_vouch_for_and_its_cleanup_deletes_it() -> TestResult {
    for (status, body) in [
        (200, labelled_record("error", "l1", "attempt-a")),
        (200, labelled_record("destroying", "l1", "attempt-a")),
        (200, deleting_record("started")),
        (200, deleting_record("destroying")),
        (200, labelled_record("started", "l1", "another-attempt")),
        (200, labelled_record("started", "another-lease", "attempt-a")),
        (200, record("started")),
    ] {
        let (fake, provider, _ledger) = restarted_finding(status, body.clone()).await?;

        let reported = reported_lost(&provider).await?;
        let response = within(provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

        assert_eq!(reported, vec![cleanup("l1", "attempt-a")?.identity], "{body}");
        assert!(provider.sandbox_for_lease(&lease()).await.is_none(), "{body}");
        assert!(cleaned(&response), "{body}: {response:?}");
        assert_eq!(fake.count("DELETE", &sandbox_route()), 1, "{body}");
    }
    Ok(())
}

/// Daytona refuses a delete while it is still changing the sandbox, so the cleanup stays unconfirmed and the broker
/// retries it until the sandbox is gone.
#[tokio::test]
async fn a_sandbox_still_being_deleted_keeps_its_cleanup_until_daytona_finishes() -> TestResult {
    let (fake, provider, _ledger) = restarted_finding(200, deleting_record("destroying")).await?;
    fake.script(
        "DELETE",
        &sandbox_route(),
        vec![
            Reply::json(400, json!({"message": "Sandbox state change in progress"})),
            Reply::json(404, json!({"message": "not found"})),
        ],
    );

    let pending = within(provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;
    let finished = within(provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

    assert!(matches!(pending, ProviderCleanupResponse::Failed { .. }), "{pending:?}");
    assert!(cleaned(&finished), "{finished:?}");
    assert_eq!(fake.count("DELETE", &sandbox_route()), 2);
    Ok(())
}

#[tokio::test]
async fn a_restart_whose_lookup_fails_keeps_the_lease_for_the_next_start() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;
    drop(rig.provider);
    rig.fake
        .json("GET", &sandbox_route(), 500, json!({"message": "unavailable"}));
    let failed = rig.fake.provider()?;
    failed.configure_dispatch_ledger(ledger(rig.directory.path())?)?;

    let recovered = within(failed.recover_dispatch()).await?;

    assert!(matches!(recovered, Err(DaytonaDispatchError::Api(_))), "{recovered:?}");
    drop(failed);
    rig.fake.json(
        "GET",
        &sandbox_route(),
        200,
        labelled_record("started", "l1", "attempt-a"),
    );
    let next = rig.fake.provider()?;
    next.configure_dispatch_ledger(ledger(rig.directory.path())?)?;
    let adopted = within(next.recover_dispatch()).await??;
    assert_eq!(adopted.into_iter().collect::<Vec<_>>(), vec![lease()]);
    assert_eq!(rig.fake.count("DELETE", &sandbox_route()), 0);
    Ok(())
}
