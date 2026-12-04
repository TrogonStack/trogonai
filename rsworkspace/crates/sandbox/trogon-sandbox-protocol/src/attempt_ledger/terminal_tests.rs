use super::*;
use crate::terminal_receipt::{TerminalQuery, TerminalReason};
use trogon_sandbox_contract::{DispatchTarget, LeaseEpoch, SandboxId, TenantId};

#[tokio::test]
async fn terminal_receipts_require_owned_and_cleaned_attempts_across_worker_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("ledger");
    let worker = WorkerId::new("recorded-worker")?;
    let reopen = || AttemptLedger::open(&file, ProviderKind::DarwinVm, Some(worker.clone()));
    let ledger = reopen()?;
    let query = TerminalQuery {
        tenant: TenantId::new("owner")?,
        identity: LeaseAttemptIdentity {
            provider: ProviderKind::DarwinVm,
            lease_id: LeaseId::new("no-ttl"),
            target: DispatchTarget {
                worker_id: worker.clone(),
                attempt_id: DispatchAttemptId::new("first")?,
                epoch: Some(LeaseEpoch::FIRST),
            },
        },
    };
    assert_eq!(ledger.terminal_reason(&query).await?, None);
    let sandbox_id = SandboxId::new("backend")?;
    ledger
        .dispatch(&query.identity, &query.tenant, || async {
            let mut unauthorized = query.clone();
            unauthorized.tenant = TenantId::new("other-tenant").map_err(|_| AttemptLedgerError::ReceiptMismatch)?;
            assert!(matches!(
                ledger.register_terminal_owner(&unauthorized).await,
                Err(AttemptLedgerError::ReceiptMismatch)
            ));
            ledger.register_terminal_owner(&query).await?;
            Ok::<_, AttemptLedgerError>(ProviderLease {
                sandbox_id: sandbox_id.clone(),
                evidence_subject: "local".into(),
                worker_id: Some(worker.clone()),
                attempt_id: Some(query.identity.target.attempt_id.clone()),
                epoch: Some(LeaseEpoch::FIRST),
            })
        })
        .await?;
    assert_eq!(ledger.terminal_reason(&query).await?, None);
    drop(ledger);
    let ledger = reopen()?;
    assert_eq!(ledger.terminal_reason(&query).await?, None);
    let cleanup = ProviderCleanupRequest {
        identity: query.identity.clone(),
        intent: CancelIntent::Release,
    };
    let failed = ledger
        .cleanup(&cleanup, Some(&query.tenant), |_| async {
            Err(std::io::Error::other("backend busy"))
        })
        .await;
    assert!(matches!(failed, ProviderCleanupResponse::Failed { .. }));
    assert_eq!(ledger.terminal_reason(&query).await?, None);
    let success = ledger
        .cleanup(&cleanup, Some(&query.tenant), |_| async { Ok::<_, std::io::Error>(()) })
        .await;
    assert!(matches!(success, ProviderCleanupResponse::Cleaned { .. }));
    drop(ledger);
    let ledger = reopen()?;
    for _ in 0..2 {
        assert_eq!(
            ledger.terminal_reason(&query).await?,
            Some(TerminalReason::WorkerStopped)
        );
    }
    let mut stale = query.clone();
    stale.identity.target.epoch = Some(LeaseEpoch::new(2)?);
    assert_eq!(ledger.terminal_reason(&stale).await?, None);
    let mut other = query.clone();
    other.tenant = TenantId::new("elsewhere")?;
    assert_eq!(ledger.terminal_reason(&other).await?, None);
    let mut unknown = query;
    unknown.identity.lease_id = LeaseId::new("unobserved");
    unknown.identity.target.attempt_id = DispatchAttemptId::new("tombstone")?;
    let tombstone = ProviderCleanupRequest {
        identity: unknown.identity.clone(),
        intent: CancelIntent::Release,
    };
    ledger
        .cleanup(&tombstone, Some(&unknown.tenant), |_| async {
            Ok::<_, std::io::Error>(())
        })
        .await;
    assert_eq!(ledger.terminal_reason(&unknown).await?, None);
    Ok(())
}
