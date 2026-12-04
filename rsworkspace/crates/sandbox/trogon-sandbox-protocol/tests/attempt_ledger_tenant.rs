//! The ledger records the tenant each attempt was dispatched for, and refuses a cleanup signed for another tenant
//! before it can change the attempt: not an allocation still in flight, and not a ready attempt.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rusqlite::Connection;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, ProviderLease, SandboxId, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, AttemptPhase, INVALID_CLEANUP_SCOPE};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn open(path: &Path) -> Result<AttemptLedger, AttemptLedgerError> {
    AttemptLedger::open(path, ProviderKind::Fly, None)
}

fn identity(ledger: &AttemptLedger) -> Result<LeaseAttemptIdentity, Box<dyn std::error::Error>> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new("lease-a"),
        provider: ProviderKind::Fly,
        target: DispatchTarget {
            epoch: None,
            worker_id: ledger.worker_id().clone(),
            attempt_id: DispatchAttemptId::new("attempt-a")?,
        },
    })
}

fn receipt() -> Result<ProviderLease, AttemptLedgerError> {
    Ok(ProviderLease {
        epoch: None,
        sandbox_id: SandboxId::new("backend-a").map_err(|error| AttemptLedgerError::Allocation(error.into()))?,
        evidence_subject: "sandbox.evidence.lease-a".to_owned(),
        worker_id: None,
        attempt_id: None,
    })
}

fn release(identity: &LeaseAttemptIdentity) -> ProviderCleanupRequest {
    ProviderCleanupRequest {
        identity: identity.clone(),
        intent: CancelIntent::Release,
    }
}

fn tenants() -> Result<(TenantId, TenantId), Box<dyn std::error::Error>> {
    Ok((TenantId::new("tenant-a")?, TenantId::new("tenant-b")?))
}

/// Cleans up `identity` as `tenant` and counts how many times the teardown ran.
async fn cleanup_as(
    ledger: &AttemptLedger,
    identity: &LeaseAttemptIdentity,
    tenant: Option<&TenantId>,
    torn_down: &AtomicUsize,
) -> ProviderCleanupResponse {
    ledger
        .cleanup(&release(identity), tenant, |_| async {
            torn_down.fetch_add(1, Ordering::SeqCst);
            Ok::<(), AttemptLedgerError>(())
        })
        .await
}

async fn phase(ledger: &AttemptLedger) -> Result<Option<AttemptPhase>, AttemptLedgerError> {
    Ok(ledger.try_states().await?.first().map(|state| state.phase))
}

fn refused(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE)
}

#[tokio::test]
async fn a_cleanup_signed_for_another_tenant_cannot_cancel_an_allocation_in_flight() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = Arc::new(open(&dir.path().join("attempts.sqlite3"))?);
    let identity = identity(&ledger)?;
    let (owner, other) = tenants()?;
    let (started_tx, started) = tokio::sync::oneshot::channel();
    let (finish_tx, finish) = tokio::sync::oneshot::channel::<()>();
    let allocation = {
        let (ledger, identity, owner) = (Arc::clone(&ledger), identity.clone(), owner.clone());
        tokio::spawn(async move {
            ledger
                .dispatch(&identity, &owner, || async move {
                    let _ = started_tx.send(());
                    let _ = finish.await;
                    receipt()
                })
                .await
        })
    };
    started.await?;

    let torn_down = AtomicUsize::new(0);
    let foreign = tokio::time::timeout(
        Duration::from_secs(5),
        cleanup_as(&ledger, &identity, Some(&other), &torn_down),
    )
    .await?;
    assert!(refused(&foreign), "{foreign:?}");
    assert_eq!(phase(&ledger).await?, Some(AttemptPhase::Starting));

    finish_tx.send(()).map_err(|_| "the allocation stopped waiting")?;
    allocation.await??;
    assert_eq!(phase(&ledger).await?, Some(AttemptPhase::Ready));
    assert_eq!(torn_down.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_ready_attempt_is_cleaned_only_by_its_own_tenant_or_the_worker_itself() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("attempts.sqlite3");
    let (owner, other) = tenants()?;
    let ledger = open(&path)?;
    let identity = identity(&ledger)?;
    ledger.dispatch(&identity, &owner, || async { receipt() }).await?;
    // The tenant is durable: a restarted worker that adopts the attempt still refuses another tenant's cleanup.
    let worker = ledger.worker_id().clone();
    drop(ledger);
    let ledger = AttemptLedger::open_for_adoption(&path, ProviderKind::Fly, Some(worker))?;
    let torn_down = AtomicUsize::new(0);

    assert!(refused(&cleanup_as(&ledger, &identity, Some(&other), &torn_down).await));
    assert_eq!(phase(&ledger).await?, Some(AttemptPhase::Ready));
    assert_eq!(torn_down.load(Ordering::SeqCst), 0);

    let own = cleanup_as(&ledger, &identity, Some(&owner), &torn_down).await;
    assert!(matches!(own, ProviderCleanupResponse::Cleaned { .. }), "{own:?}");
    assert_eq!(torn_down.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_the_worker_starts_itself_names_no_tenant_and_is_never_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (owner, _) = tenants()?;
    let ledger = open(&dir.path().join("attempts.sqlite3"))?;
    let identity = identity(&ledger)?;
    ledger.dispatch(&identity, &owner, || async { receipt() }).await?;
    let torn_down = AtomicUsize::new(0);

    let purged = cleanup_as(&ledger, &identity, None, &torn_down).await;
    assert!(matches!(purged, ProviderCleanupResponse::Cleaned { .. }), "{purged:?}");
    assert_eq!(torn_down.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_redelivered_dispatch_for_another_tenant_is_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (owner, other) = tenants()?;
    let ledger = open(&dir.path().join("attempts.sqlite3"))?;
    let identity = identity(&ledger)?;
    ledger.dispatch(&identity, &owner, || async { receipt() }).await?;

    let foreign = ledger.dispatch(&identity, &other, || async { receipt() }).await;
    assert!(
        matches!(foreign, Err(AttemptLedgerError::AttemptIdentityReused)),
        "{foreign:?}"
    );
    assert!(ledger.dispatch(&identity, &owner, || async { receipt() }).await.is_ok());
    Ok(())
}

#[tokio::test]
async fn a_ledger_written_before_tenants_were_recorded_still_opens() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("attempts.sqlite3");
    let (owner, other) = tenants()?;
    let ledger = open(&path)?;
    let identity = identity(&ledger)?;
    ledger.dispatch(&identity, &owner, || async { receipt() }).await?;
    drop(ledger);
    Connection::open(&path)?.execute_batch("ALTER TABLE attempts DROP COLUMN tenant;")?;

    // An attempt recorded without a tenant has nothing to compare, so its cleanup proceeds as before.
    let ledger = open(&path)?;
    let torn_down = AtomicUsize::new(0);
    let cleaned = cleanup_as(&ledger, &identity, Some(&other), &torn_down).await;
    assert!(
        matches!(cleaned, ProviderCleanupResponse::Cleaned { .. }),
        "{cleaned:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_cancel_before_any_allocation_refuses_a_later_receipt() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = open(&dir.path().join("attempts.sqlite3"))?;
    let identity = identity(&ledger)?;
    let cleaned = cleanup_as(&ledger, &identity, None, &AtomicUsize::new(0)).await;
    assert!(
        matches!(cleaned, ProviderCleanupResponse::Cleaned { .. }),
        "{cleaned:?}"
    );
    let recorded = ledger.record_backend_receipt(&identity, receipt()?).await;
    assert!(matches!(recorded, Err(AttemptLedgerError::ReceiptMismatch)));
    Ok(())
}

#[tokio::test]
async fn a_cleanup_before_any_dispatch_keeps_the_tenant_it_was_signed_for() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (owner, other) = tenants()?;
    let ledger = open(&dir.path().join("attempts.sqlite3"))?;
    let identity = identity(&ledger)?;
    let cleaned = cleanup_as(&ledger, &identity, Some(&owner), &AtomicUsize::new(0)).await;
    assert!(
        matches!(cleaned, ProviderCleanupResponse::Cleaned { .. }),
        "{cleaned:?}"
    );

    // The attempt stays cancelled for its own tenant, and another tenant cannot claim its id.
    let own = ledger.dispatch(&identity, &owner, || async { receipt() }).await;
    assert!(matches!(own, Err(AttemptLedgerError::Cancelled)), "{own:?}");
    let foreign = ledger.dispatch(&identity, &other, || async { receipt() }).await;
    assert!(
        matches!(foreign, Err(AttemptLedgerError::AttemptIdentityReused)),
        "{foreign:?}"
    );
    Ok(())
}
