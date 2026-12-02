//! Targeted dispatch: each attempt is kept in the dispatch ledger, so a repeat gets its first receipt, a cleanup is
//! confirmed only once the sandbox is gone, and a cleanup that failed can be retried until it is.

mod provider_support;
mod support;

use std::path::Path;
use std::sync::Arc;

use provider_support::*;
use serde_json::json;
use tempfile::TempDir;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, WorkerAuthorityRequest, WorkerAuthorityResponse,
    WorkerId,
};
use trogon_sandbox_protocol::{AttemptLedger, AuthorityConfig, AuthorityMode, AuthorityOracle, OracleError, Provider};
use trogon_sandbox_vercel_worker::{VercelDispatchError, VercelWorkerProvider};

const WORKER: &str = "vercel-worker-1";
/// A targeted sandbox is named after its attempt.
const ATTEMPT: &str = "attempt-a";
const SANDBOX: &str = "/v2/sandboxes/attempt-a";

struct Rig {
    fake: Fake,
    provider: VercelWorkerProvider,
    directory: TempDir,
}

fn ledger(directory: &Path) -> Result<Arc<AttemptLedger>, Boxed> {
    Ok(Arc::new(AttemptLedger::open(
        directory.join("ledger.sqlite3"),
        ProviderKind::Vercel,
        Some(WorkerId::new(WORKER)?),
    )?))
}

impl Rig {
    async fn start() -> Result<Self, Boxed> {
        let fake = Fake::start().await?;
        fake.created_as(ATTEMPT);
        fake.on("DELETE", SANDBOX, 200, json!({}));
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
        self.fake.count("POST", "/v2/sandboxes")
    }

    fn deletes(&self) -> usize {
        self.fake.count("DELETE", SANDBOX)
    }
}

fn target(attempt: &str) -> Result<DispatchTarget, Boxed> {
    Ok(DispatchTarget {
        worker_id: WorkerId::new(WORKER)?,
        attempt_id: DispatchAttemptId::new(attempt)?,
        epoch: Some(LeaseEpoch::new(1)?),
    })
}

fn dispatch(lease: &str, attempt: &str) -> Result<ProviderDispatchPayload, Boxed> {
    Ok(ProviderDispatchPayload {
        lease_id: lease_id(lease),
        request: request()?,
        correlation_id: None,
        resolved_drives: Vec::new(),
        target: Some(target(attempt)?),
    })
}

fn cleanup(lease: &str, attempt: &str) -> Result<ProviderCleanupRequest, Boxed> {
    Ok(ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: lease_id(lease),
            provider: ProviderKind::Vercel,
            target: target(attempt)?,
        },
        intent: CancelIntent::Release,
    })
}

fn cleaned(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Cleaned { .. })
}

#[tokio::test]
async fn a_targeted_dispatch_receipt_names_the_worker_attempt_and_epoch() -> TestResult {
    let rig = Rig::start().await?;

    let receipt = within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?, None)).await??;

    assert_eq!(receipt.sandbox_id.as_str(), ATTEMPT);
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

    let first = within(rig.provider.lease_dispatch(&payload, None)).await??;
    let second = within(rig.provider.lease_dispatch(&payload, None)).await??;

    assert_eq!(first, second);
    assert_eq!(rig.creates(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_deletes_the_sandbox_once_and_a_repeat_is_confirmed_without_deleting() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?, None)).await??;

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
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?, None)).await??;
    rig.fake.script(
        "DELETE",
        SANDBOX,
        vec![(500, json!({"error": {"message": "boom"}})), (200, json!({}))],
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
    within(rig.provider.lease_dispatch(&payload, None)).await??;
    within(rig.provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

    let again = within(rig.provider.lease_dispatch(&payload, None)).await?;

    assert!(matches!(again, Err(VercelDispatchError::Ledger(_))), "{again:?}");
    assert_eq!(rig.creates(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_after_a_restart_deletes_the_sandbox_the_receipt_names() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?, None)).await??;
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
async fn a_targeted_create_asks_vercel_for_the_name_the_receipt_records() -> TestResult {
    let rig = Rig::start().await?;

    let receipt = within(rig.provider.lease_dispatch(&dispatch("l1", ATTEMPT)?, None)).await??;

    let creates = rig.fake.calls("POST", "/v2/sandboxes");
    assert_eq!(creates.len(), 1);
    assert_eq!(creates[0].body["name"], ATTEMPT, "{}", creates[0].body);
    assert_eq!(receipt.sandbox_id.as_str(), ATTEMPT);
    Ok(())
}

#[tokio::test]
async fn a_legacy_lease_leaves_the_sandbox_name_to_vercel() -> TestResult {
    let fake = Fake::start().await?;
    fake.created();
    let provider = fake.provider()?;

    let lease = within(provider.lease(&request()?, &lease_id("l1"))).await??;

    let creates = fake.calls("POST", "/v2/sandboxes");
    assert_eq!(creates.len(), 1);
    assert!(creates[0].body.get("name").is_none(), "{}", creates[0].body);
    assert_eq!(lease.sandbox_id.as_str(), "sbx-a");
    Ok(())
}

/// A create whose answer is lost may still have made the sandbox. The receipt names it before the create is sent, so
/// a cleanup deletes it by that name, even after a restart and when the first delete fails.
#[tokio::test]
async fn a_create_that_fails_after_reaching_vercel_is_cleaned_up_by_its_recorded_name() -> TestResult {
    let rig = Rig::start().await?;
    rig.fake.on("POST", "/v2/sandboxes", 200, json!({"unexpected": true}));

    let launched = within(rig.provider.lease_dispatch(&dispatch("l1", ATTEMPT)?, None)).await?;
    assert!(launched.is_err(), "{launched:?}");
    assert_eq!(rig.creates(), 1);

    let rig = rig.restarted()?;
    rig.fake.script(
        "DELETE",
        SANDBOX,
        vec![(500, json!({"error": {"message": "boom"}})), (200, json!({}))],
    );
    let failed = within(rig.provider.cleanup_dispatch(&cleanup("l1", ATTEMPT)?, None)).await?;
    assert!(matches!(failed, ProviderCleanupResponse::Failed { .. }), "{failed:?}");

    let retried = within(rig.provider.cleanup_dispatch(&cleanup("l1", ATTEMPT)?, None)).await?;
    assert!(cleaned(&retried), "{retried:?}");
    assert_eq!(rig.deletes(), 2);
    assert_eq!(rig.provider.active_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_create_vercel_refused_is_cleaned_up_once_its_name_is_not_found() -> TestResult {
    let rig = Rig::start().await?;
    rig.fake
        .on("POST", "/v2/sandboxes", 400, json!({"error": {"message": "refused"}}));
    rig.fake
        .on("DELETE", SANDBOX, 404, json!({"error": {"message": "not found"}}));

    let launched = within(rig.provider.lease_dispatch(&dispatch("l1", ATTEMPT)?, None)).await?;
    let response = within(rig.provider.cleanup_dispatch(&cleanup("l1", ATTEMPT)?, None)).await?;

    assert!(launched.is_err(), "{launched:?}");
    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.deletes(), 1);
    Ok(())
}

/// A request that fails the worker's own checks never reaches Vercel and records no receipt, so its cleanup has
/// nothing to delete.
#[tokio::test]
async fn a_dispatch_refused_before_create_is_cleaned_up_without_a_delete() -> TestResult {
    let rig = Rig::start().await?;
    let mut payload = dispatch("l1", ATTEMPT)?;
    payload.request = request_with(|wire| wire["ttl_seconds"] = json!(10_000_000))?;

    let launched = within(rig.provider.lease_dispatch(&payload, None)).await?;
    let response = within(rig.provider.cleanup_dispatch(&cleanup("l1", ATTEMPT)?, None)).await?;

    assert!(
        matches!(launched, Err(VercelDispatchError::Provider(_))),
        "{launched:?}"
    );
    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.fake.total(), 0, "nothing reached Vercel");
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

    let foreign = within(rig.provider.lease_dispatch(&foreign, None)).await?;
    let untargeted = within(rig.provider.lease_dispatch(&untargeted, None)).await?;

    assert!(
        matches!(foreign, Err(VercelDispatchError::TargetMismatch)),
        "{foreign:?}"
    );
    assert!(
        matches!(untargeted, Err(VercelDispatchError::Untargeted)),
        "{untargeted:?}"
    );
    assert_eq!(rig.creates(), 0);
    Ok(())
}

#[tokio::test]
async fn a_worker_without_a_ledger_takes_no_targeted_dispatch_or_cleanup() -> TestResult {
    let fake = Fake::start().await?;
    let provider = fake.provider()?;

    let dispatched = within(provider.lease_dispatch(&dispatch("l1", "attempt-a")?, None)).await?;
    let cleaned_up = within(provider.cleanup_dispatch(&cleanup("l1", "attempt-a")?, None)).await?;

    assert!(
        matches!(dispatched, Err(VercelDispatchError::NotConfigured)),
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
        matches!(second, Err(VercelDispatchError::AlreadyConfigured)),
        "{second:?}"
    );
    Ok(())
}

/// A broker that records every attempt reported lost and answers each check with nothing owned.
#[derive(Default)]
struct RecordingBroker(std::sync::Mutex<Vec<LeaseAttemptIdentity>>);

#[async_trait::async_trait]
impl AuthorityOracle for RecordingBroker {
    async fn owned(&self, request: &WorkerAuthorityRequest) -> Result<WorkerAuthorityResponse, OracleError> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(request.lost.iter().cloned());
        Ok(WorkerAuthorityResponse::default())
    }
}

#[tokio::test]
async fn a_restarted_worker_reports_the_attempt_it_lost_on_its_authority_check() -> TestResult {
    let rig = Rig::start().await?;
    within(rig.provider.lease_dispatch(&dispatch("l1", "attempt-a")?, None)).await??;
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
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(reported, vec![cleanup("l1", "attempt-a")?.identity]);
    Ok(())
}
