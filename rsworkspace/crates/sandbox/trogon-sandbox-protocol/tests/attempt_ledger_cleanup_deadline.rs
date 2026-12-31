#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, AttemptPhase, WORKER_CLEANUP_REPLY_TIMEOUT};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn tenant() -> Result<TenantId, trogon_sandbox_contract::TenantIdError> {
    TenantId::new("tenant-a")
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

#[tokio::test]
async fn a_cleanup_waiting_for_a_held_ledger_gate_fails_before_the_broker_window() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = Arc::new(AttemptLedger::open(
        dir.path().join("attempts.sqlite3"),
        ProviderKind::Fly,
        None,
    )?);
    let identity = identity(&ledger)?;
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let (cleanup_done_tx, cleanup_done_rx) = tokio::sync::oneshot::channel::<()>();
    let (start_allocation_tx, start_allocation_rx) = tokio::sync::oneshot::channel();
    let holder = tokio::spawn({
        let ledger = Arc::clone(&ledger);
        let identity = identity.clone();
        let start_ledger = Arc::clone(&ledger);
        let start_identity = identity.clone();
        let tenant = tenant()?;
        async move {
            ledger
                .dispatch_with_deferred_start(&identity, &tenant, move || async move {
                    let _ = started_tx.send(());
                    let _ = cleanup_done_rx.await;
                    let started = start_ledger.start_allocation(&start_identity).await;
                    let _ = start_allocation_tx.send(started);
                    Err::<ProviderLease, AttemptLedgerError>(AttemptLedgerError::Allocation(
                        "holder stops after cleanup".into(),
                    ))
                })
                .await
        }
    });
    started_rx.await.expect("holder acquires the ledger gate");

    let teardowns = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&teardowns);
    let request = ProviderCleanupRequest {
        identity: identity.clone(),
        intent: CancelIntent::Release,
    };
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let deadline = started + WORKER_CLEANUP_REPLY_TIMEOUT - Duration::from_secs(5);
    let response = tokio::time::timeout(
        WORKER_CLEANUP_REPLY_TIMEOUT + Duration::from_secs(5),
        ledger.cleanup_until(deadline, &request, None, move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            async { Ok::<(), AttemptLedgerError>(()) }
        }),
    )
    .await
    .expect("cleanup should return before the test deadline");
    let elapsed = started.elapsed();
    let _ = cleanup_done_tx.send(());
    let start_allocation = start_allocation_rx
        .await
        .expect("deferred dispatch reports start_allocation");
    tokio::time::resume();
    holder.abort();

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert!(
        elapsed < WORKER_CLEANUP_REPLY_TIMEOUT,
        "cleanup took {elapsed:?}, not less than the broker's {WORKER_CLEANUP_REPLY_TIMEOUT:?}"
    );
    assert!(
        matches!(start_allocation, Err(AttemptLedgerError::CancelledDuringAllocation)),
        "{start_allocation:?}"
    );
    assert_eq!(teardowns.load(Ordering::SeqCst), 0);
    let states = ledger.try_states().await?;
    assert_eq!(
        states.first().map(|state| state.phase),
        Some(AttemptPhase::CleanupRequested),
        "the cleanup mark must be durable before waiting for the gate"
    );
    Ok(())
}
