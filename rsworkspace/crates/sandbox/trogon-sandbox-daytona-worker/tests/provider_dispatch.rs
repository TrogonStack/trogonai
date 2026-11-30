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

    /// The same worker after a restart: a new provider on the ledger the last one kept.
    fn restarted(self) -> Result<Self, Boxed> {
        let provider = self.fake.provider()?;
        drop(self.provider);
        provider.configure_dispatch_ledger(ledger(self.directory.path())?)?;
        Ok(Self { provider, ..self })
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
    let rig = rig.restarted()?;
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

#[tokio::test]
async fn a_restarted_worker_reports_the_attempt_it_lost_on_its_authority_check() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?)).await??;
    let rig = rig.restarted()?;
    let provider = Arc::new(rig.provider);
    let broker = Arc::new(RecordingBroker::default());
    let mut guard = provider.authority_guard(
        AuthorityConfig::new(AuthorityMode::Off),
        WorkerId::new(WORKER)?,
        broker.clone(),
    );

    guard.tick().await;

    let reported = broker
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(reported, vec![cleanup("l1", "attempt-a")?.identity]);
    Ok(())
}
