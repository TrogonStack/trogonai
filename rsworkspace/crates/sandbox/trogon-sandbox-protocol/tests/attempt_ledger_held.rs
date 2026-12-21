//! The leases a ledger still has a backend receipt for, which a worker counts toward its capacity.

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest,
    ProviderKind, ProviderLease, SandboxId,
};
use trogon_sandbox_protocol::AttemptLedger;

type Boxed = Box<dyn std::error::Error + Send + Sync>;
type TestResult = Result<(), Boxed>;

fn identity(ledger: &AttemptLedger, lease: &str, attempt: &str) -> Result<LeaseAttemptIdentity, Boxed> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new(lease),
        provider: ProviderKind::Fly,
        target: DispatchTarget {
            epoch: None,
            worker_id: ledger.worker_id().clone(),
            attempt_id: DispatchAttemptId::new(attempt)?,
        },
    })
}

fn receipt(sandbox: &str) -> Result<ProviderLease, Boxed> {
    Ok(ProviderLease {
        epoch: None,
        sandbox_id: SandboxId::new(sandbox)?,
        evidence_subject: format!("sandbox.evidence.{sandbox}"),
        worker_id: None,
        attempt_id: None,
    })
}

#[tokio::test]
async fn a_lease_with_a_receipt_is_held_until_its_cleanup_and_through_a_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ledger.sqlite3");
    let ledger = AttemptLedger::open(&path, ProviderKind::Fly, None)?;
    let held = identity(&ledger, "lease-a", "attempt-a")?;
    let failed = identity(&ledger, "lease-b", "attempt-b")?;
    ledger
        .dispatch(&held, &trogon_sandbox_contract::TenantId::new("tenant-a")?, || async {
            receipt("backend-a")
        })
        .await?;
    let refused = ledger
        .dispatch(
            &failed,
            &trogon_sandbox_contract::TenantId::new("tenant-a")?,
            || async { Err::<ProviderLease, Boxed>("no capacity".into()) },
        )
        .await;
    assert!(refused.is_err());
    assert_eq!(
        ledger.held_leases().await?,
        [LeaseId::new("lease-a")].into(),
        "an allocation that returned no receipt holds nothing known"
    );

    drop(ledger);
    let ledger = AttemptLedger::open(&path, ProviderKind::Fly, None)?;
    assert_eq!(
        ledger.held_leases().await?,
        [LeaseId::new("lease-a")].into(),
        "a restart queues the attempt for cleanup, but its backend resource is still there"
    );

    let request = ProviderCleanupRequest {
        identity: held,
        intent: CancelIntent::Release,
    };
    ledger.cleanup(&request, None, |_| async { Ok::<(), Boxed>(()) }).await;
    assert!(ledger.held_leases().await?.is_empty());
    Ok(())
}
