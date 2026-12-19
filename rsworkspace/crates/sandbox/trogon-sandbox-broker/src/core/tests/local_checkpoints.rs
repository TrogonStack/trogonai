use super::*;
use trogon_sandbox_contract::{
    CheckpointId, CheckpointLeaseRequest, CheckpointLeaseResponse, DispatchAttemptId, LeaseAccounting,
    LeaseDispatchAttempt, LeaseEpoch, ResetLeaseRequest, ResetLeaseResponse, WorkerId,
};

struct CheckpointBus;

#[async_trait::async_trait]
impl crate::bus::BrokerBus for CheckpointBus {
    async fn request(&self, subject: &str, bytes: Bytes) -> anyhow::Result<Bytes> {
        let expected = CheckpointId::new("saved")?;
        let lease = LeaseId::new("counter");
        let worker = WorkerId::new("owner")?;
        if subject == subjects::worker_checkpoint(ProviderKind::Mock, &worker, &lease) {
            let body: CheckpointLeaseRequest = serde_json::from_slice(&bytes)?;
            assert_eq!(body.lease_id, lease);
            Ok(serde_json::to_vec(&CheckpointLeaseResponse::Checkpointed {
                checkpoint_id: expected,
            })?
            .into())
        } else {
            assert_eq!(subject, subjects::worker_reset(ProviderKind::Mock, &worker, &lease));
            let body: ResetLeaseRequest = serde_json::from_slice(&bytes)?;
            assert_eq!(body.lease_id, lease);
            assert_eq!(body.checkpoint_id, Some(expected));
            Ok(serde_json::to_vec(&ResetLeaseResponse::Reset)?.into())
        }
    }

    async fn publish(&self, subject: &str, _: Bytes) -> anyhow::Result<()> {
        anyhow::bail!("unexpected publish to {subject}")
    }
}

#[tokio::test]
async fn local_checkpoints_use_the_assigned_workers_capabilities_and_preserve_the_fence() -> TestResult {
    let mut core = make_core_with_bus(Arc::new(CheckpointBus))?;
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    core.worker_registry = registry.clone();
    let tenant = TenantId::new("acme")?;
    let lease = LeaseId::new("counter");
    let mut record = running_source_record(&tenant, &lease)?;
    record.worker_id = Some(WorkerId::new("owner")?);
    record.epoch = Some(LeaseEpoch::new(3)?);
    record.dispatch_attempt = Some(LeaseDispatchAttempt {
        required_cpu_time_limit: Default::default(),
        id: DispatchAttemptId::new("attempt")?,
        epoch: record.epoch,
        idempotency_key: LeaseRequestKey::new("key")?,
        accounting: LeaseAccounting::Tenant,
        cleanup_reason: None,
        cleanup_started_at: None,
        sandbox_lost: false,
        pending_dispatch: None,
    });
    core.active_leases.put(&record).await?;
    let checkpoint = CheckpointLeaseRequest {
        tenant: tenant.clone(),
        lease_id: lease.clone(),
    };
    let saved = CheckpointId::new("saved")?;
    let reset = ResetLeaseRequest {
        tenant: tenant.clone(),
        lease_id: lease.clone(),
        checkpoint_id: Some(saved.clone()),
    };

    let mut profile = default_capability_profile();
    profile.snapshot.can_checkpoint = CapabilitySupport::Supported;
    profile.snapshot.can_reset = CapabilitySupport::Supported;
    registry
        .inject(worker_heartbeat("other", record.provider, profile.clone())?)
        .await;
    assert_eq!(
        core.handle_checkpoint_lease(checkpoint.clone()).await,
        CheckpointLeaseResponse::Denied(LeaseError::CheckpointUnsupported)
    );
    profile.snapshot.can_reset = CapabilitySupport::Unsupported;
    registry
        .inject(worker_heartbeat("owner", record.provider, profile.clone())?)
        .await;
    assert_eq!(
        core.handle_reset_lease(reset.clone()).await,
        ResetLeaseResponse::Denied(LeaseError::ResetUnsupported)
    );
    assert_eq!(
        core.handle_checkpoint_lease(checkpoint.clone()).await,
        CheckpointLeaseResponse::Checkpointed { checkpoint_id: saved }
    );
    profile.snapshot.can_reset = CapabilitySupport::Supported;
    registry
        .inject(worker_heartbeat("owner", record.provider, profile)?)
        .await;
    assert_eq!(core.handle_reset_lease(reset.clone()).await, ResetLeaseResponse::Reset);
    assert_eq!(core.active_leases.get(&lease).await?, Some(record.clone()));

    let foreign = CheckpointLeaseRequest {
        tenant: TenantId::new("other")?,
        ..checkpoint
    };
    assert_eq!(
        core.handle_checkpoint_lease(foreign).await,
        CheckpointLeaseResponse::Denied(LeaseError::LeaseNotFound {
            lease_id: lease.clone()
        })
    );
    record.status = LeaseStatus::Paused;
    core.active_leases.put(&record).await?;
    assert_eq!(
        core.handle_reset_lease(reset).await,
        ResetLeaseResponse::Denied(LeaseError::LeaseNotRunning { lease_id: lease })
    );
    Ok(())
}

struct RefusingBus;

#[async_trait::async_trait]
impl crate::bus::BrokerBus for RefusingBus {
    async fn request(&self, _: &str, _: Bytes) -> anyhow::Result<Bytes> {
        Ok(Bytes::from_static(
            br#"{"error":"dispatch_auth","message":"request is not signed"}"#,
        ))
    }

    async fn publish(&self, subject: &str, _: Bytes) -> anyhow::Result<()> {
        anyhow::bail!("unexpected publish to {subject}")
    }
}

#[tokio::test]
async fn a_refused_checkpoint_or_reset_names_its_own_operation() -> TestResult {
    let mut core = make_core_with_bus(Arc::new(RefusingBus))?;
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    core.worker_registry = registry.clone();
    let tenant = TenantId::new("acme")?;
    let lease = LeaseId::new("counter");
    let mut record = running_source_record(&tenant, &lease)?;
    record.worker_id = Some(WorkerId::new("owner")?);
    record.epoch = Some(LeaseEpoch::new(3)?);
    core.active_leases.put(&record).await?;
    let mut profile = default_capability_profile();
    profile.snapshot.can_checkpoint = CapabilitySupport::Supported;
    profile.snapshot.can_reset = CapabilitySupport::Supported;
    registry
        .inject(worker_heartbeat("owner", record.provider, profile)?)
        .await;
    let refused = |operation: &str| LeaseError::Backend {
        message: format!("worker refused {operation} (dispatch_auth): request is not signed"),
    };

    assert_eq!(
        core.handle_checkpoint_lease(CheckpointLeaseRequest {
            tenant: tenant.clone(),
            lease_id: lease.clone(),
        })
        .await,
        CheckpointLeaseResponse::Denied(refused("checkpoint"))
    );
    assert_eq!(
        core.handle_reset_lease(ResetLeaseRequest {
            tenant,
            lease_id: lease,
            checkpoint_id: None,
        })
        .await,
        ResetLeaseResponse::Denied(refused("reset"))
    );
    Ok(())
}
