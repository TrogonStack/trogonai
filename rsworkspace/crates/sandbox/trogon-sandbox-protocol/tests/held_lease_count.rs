//! A worker's lease count: the leases it serves and the ones its ledger still holds a receipt for, each once.

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest,
    ProviderKind, ProviderLease, SandboxId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, held_lease_count};

type Boxed<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
type TestResult = Boxed<()>;

fn leases(ids: &[&str]) -> Vec<LeaseId> {
    ids.iter().map(|id| LeaseId::new(*id)).collect()
}

fn identity(ledger: &AttemptLedger, lease: &str) -> Boxed<LeaseAttemptIdentity> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new(lease),
        provider: ProviderKind::Fly,
        target: DispatchTarget {
            epoch: None,
            worker_id: ledger.worker_id().clone(),
            attempt_id: DispatchAttemptId::new(format!("attempt-{lease}"))?,
        },
    })
}

async fn dispatched(ledger: &AttemptLedger, lease: &str) -> Boxed<LeaseAttemptIdentity> {
    let identity = identity(ledger, lease)?;
    ledger
        .dispatch(
            &identity,
            &trogon_sandbox_contract::TenantId::new("tenant-a")?,
            || async {
                Ok::<_, AttemptLedgerError>(ProviderLease {
                    epoch: None,
                    sandbox_id: SandboxId::new(format!("sandbox-{lease}"))
                        .map_err(|error| AttemptLedgerError::Allocation(error.into()))?,
                    evidence_subject: format!("sandbox.evidence.{lease}"),
                    worker_id: None,
                    attempt_id: None,
                })
            },
        )
        .await?;
    Ok(identity)
}

#[tokio::test]
async fn without_a_ledger_only_the_served_leases_count_each_once() -> TestResult {
    assert_eq!(held_lease_count(None, leases(&["a", "a", "b"])).await, 2);
    assert_eq!(held_lease_count(None, Vec::new()).await, 0);
    Ok(())
}

#[tokio::test]
async fn the_ledgers_receipted_leases_count_once_beside_the_served_ones_until_cleaned() -> TestResult {
    let directory = tempfile::tempdir()?;
    let ledger = AttemptLedger::open(directory.path().join("ledger.sqlite3"), ProviderKind::Fly, None)?;
    dispatched(&ledger, "b").await?;
    let lost = dispatched(&ledger, "c").await?;

    assert_eq!(held_lease_count(Some(&ledger), leases(&["a", "b"])).await, 3);

    let request = ProviderCleanupRequest {
        identity: lost,
        intent: CancelIntent::Release,
    };
    ledger
        .cleanup(&request, None, |_| async { Ok::<(), std::io::Error>(()) })
        .await;
    assert_eq!(held_lease_count(Some(&ledger), leases(&["a", "b"])).await, 2);
    Ok(())
}

#[tokio::test]
async fn a_ledger_that_cannot_be_read_leaves_the_served_leases_counted() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("ledger.sqlite3");
    let ledger = AttemptLedger::open(&path, ProviderKind::Fly, None)?;
    dispatched(&ledger, "c").await?;
    std::fs::remove_file(&path)?;

    assert!(ledger.held_leases().await.is_err(), "the ledger should be unreadable");
    assert_eq!(held_lease_count(Some(&ledger), leases(&["a", "b"])).await, 2);
    Ok(())
}
