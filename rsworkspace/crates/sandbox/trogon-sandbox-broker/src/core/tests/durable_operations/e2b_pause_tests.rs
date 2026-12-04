use super::*;
use crate::active_lease::NatsKvActiveLeaseStore;
use crate::test_support::LocalNats;
use trogon_sandbox_contract::{ExactSandboxFreezeRequest, SandboxPauseObservation};

/// A pre-upgrade worker acknowledged the pause. Every subsequent request must be read-only.
struct PauseWorker {
    observation: SandboxPauseObservation,
    inspections: AtomicU32,
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for PauseWorker {
    async fn request(&self, subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        let request: SandboxFreezeRequest = serde_json::from_slice(&payload)?;
        if subject == subjects::provider_pause(ProviderKind::E2b, &request.lease_id) {
            return freeze_reply(SandboxFreezeResponse::Done);
        }
        anyhow::ensure!(subject == subjects::provider_inspect_pause(ProviderKind::E2b, &request.lease_id));
        let inspect: ExactSandboxFreezeRequest = serde_json::from_slice(&payload)?;
        anyhow::ensure!(inspect.sandbox_id.as_str() == "native-pause");
        self.inspections.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::to_vec(&self.observation)?.into())
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

async fn recover(observation: SandboxPauseObservation, expected: LeaseStatus) -> TestResult {
    let tenant = TenantId::new("t")?;
    let lease = LeaseId::new("recover-pause");
    let nats = LocalNats::start().await;
    let js = async_nats::jetstream::new(nats.fresh_client().await);
    let active = Arc::new(NatsKvActiveLeaseStore::new(js.clone(), "leases").await?);
    let ledger = Arc::new(NatsKvOperationStore::new(js, "operations", 1).await?);
    let mut record = running_source_record(&tenant, &lease)?;
    record.sandbox_id = "native-pause".into();
    record.provider = ProviderKind::E2b;
    active.put(&record).await?;
    let worker = Arc::new(PauseWorker {
        observation: SandboxPauseObservation::Transitioning,
        inspections: AtomicU32::new(0),
    });
    let core = core_over(worker.clone(), active.clone(), ledger.clone(), "broker-a")?;
    let req = pause_with(&tenant, &lease, "pause-1", 600)?;
    let original = core.handle_pause_lease(req.clone()).await;
    assert!(matches!(original, PauseLeaseResponse::Paused { .. }));
    core.reconcile_stalled_freezes().await;
    assert_eq!(worker.inspections.load(Ordering::SeqCst), 1);
    assert_eq!(active.get(&lease).await?.context("lease")?.status, LeaseStatus::Paused);
    drop(core);

    let worker = Arc::new(PauseWorker {
        observation,
        inspections: AtomicU32::new(0),
    });
    let replacement = core_over(worker.clone(), active.clone(), ledger, "broker-b")?;
    replacement.recover_operations().await;
    replacement.reconcile_stalled_freezes().await;
    // Operation history is immutable. A replay cannot reapply the old effect.
    assert_eq!(replacement.handle_pause_lease(req).await, original);
    replacement.reconcile_stalled_freezes().await;
    let current = active.get(&lease).await?.context("recovered lease")?;
    let listed = replacement
        .handle_list_leases(ListLeasesRequest {
            tenant,
            tags: SandboxTags::default(),
            status_filter: None,
            cursor: None,
            limit: None,
        })
        .await;
    assert!(listed.denied.is_none());
    assert_eq!(listed.leases.len(), 1);
    assert_eq!(listed.leases[0].lease_id, lease);
    assert_eq!(listed.leases[0].status, expected);
    assert_eq!(current.status, expected);
    assert_eq!(current.pause_confirmed_at.is_some(), expected == LeaseStatus::Paused);
    assert_eq!(
        current.paused_remaining_seconds.is_some(),
        expected == LeaseStatus::Paused
    );
    assert_eq!(worker.inspections.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn acknowledged_e2b_pause_rollback_restores_running_after_recovery_and_replay() -> TestResult {
    recover(SandboxPauseObservation::Running, LeaseStatus::Running).await
}

#[tokio::test]
async fn completed_e2b_pause_survives_recovery_and_replay() -> TestResult {
    recover(SandboxPauseObservation::FullSnapshot, LeaseStatus::Paused).await
}
