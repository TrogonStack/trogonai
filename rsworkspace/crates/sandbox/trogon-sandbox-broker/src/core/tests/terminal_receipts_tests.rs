use super::*;
use crate::core::lock::lock;
use crate::usage_store::{UsageEntry, UsageStoreError};
use std::sync::atomic::AtomicBool;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, LeaseAccounting, LeaseDispatchAttempt, LeaseEpoch, ProviderCleanupRequest,
    ProviderCleanupResponse,
};
use trogon_sandbox_protocol::{
    DispatchSigner,
    terminal_receipt::{TerminalQuery, TerminalReason, TerminalSigner, TerminalTrust},
};

#[derive(Clone, Copy)]
enum Mode {
    Offline,
    Foreign,
    Stale,
    Confirm,
    LoseCleanup,
    Duplicate,
}

struct Workers {
    a: TerminalSigner,
    b: TerminalSigner,
    mode: Mutex<Mode>,
    events: AtomicU32,
    simultaneous: tokio::sync::Barrier,
}

#[derive(Default)]
struct FallibleUsage {
    inner: InMemoryLeaseUsageStore,
    fail: AtomicBool,
}

#[async_trait::async_trait]
impl LeaseUsageStore for FallibleUsage {
    async fn modify(
        &self,
        lease: &LeaseRecord,
        change: &(dyn for<'e> Fn(&'e mut UsageEntry) + Send + Sync),
    ) -> Result<(), UsageStoreError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(UsageStoreError::RetriesExhausted);
        }
        self.inner.modify(lease, change).await
    }

    async fn get(&self, tenant: &TenantId, lease: &LeaseId) -> Result<Option<UsageEntry>, UsageStoreError> {
        self.inner.get(tenant, lease).await
    }

    async fn tenant_entries(&self, tenant: &TenantId) -> Result<Vec<UsageEntry>, UsageStoreError> {
        self.inner.tenant_entries(tenant).await
    }
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for Workers {
    async fn request(&self, subject: &str, body: Bytes) -> anyhow::Result<Bytes> {
        let mode = *lock(&self.mode);
        if subject.ends_with(".terminal_status") {
            let mut query: TerminalQuery = serde_json::from_slice(&body)?;
            if query.identity.target.worker_id.as_str() == "other" && !matches!(mode, Mode::Duplicate) {
                return Ok(Bytes::from_static(b"null"));
            }
            assert_eq!(
                subject,
                subjects::worker_terminal_status(&query.identity.target.worker_id)
            );
            let signer = match mode {
                Mode::Duplicate => {
                    assert_eq!(query.identity.target.worker_id.as_str(), "other");
                    self.simultaneous.wait().await;
                    &self.b
                }
                Mode::Offline => anyhow::bail!("disconnected"),
                Mode::Foreign => &self.b,
                Mode::Stale => {
                    query.identity.target.epoch = Some(LeaseEpoch::new(2)?);
                    &self.a
                }
                Mode::Confirm | Mode::LoseCleanup => &self.a,
            };
            return Ok(serde_json::to_vec(&signer.sign(&query, TerminalReason::WorkerStopped)?)?.into());
        }
        let cleanup: ProviderCleanupRequest = serde_json::from_slice(&body)?;
        assert_eq!(
            cleanup.identity.target.worker_id.as_str(),
            if matches!(mode, Mode::Duplicate) {
                "other"
            } else {
                "owner"
            }
        );
        assert_eq!(cleanup.identity.target.epoch, Some(LeaseEpoch::FIRST));
        assert_eq!(cleanup.intent, CancelIntent::Release);
        if matches!(mode, Mode::LoseCleanup) {
            anyhow::bail!("lost reply");
        }
        Ok(serde_json::to_vec(&ProviderCleanupResponse::Cleaned {
            identity: cleanup.identity,
            intent: cleanup.intent,
        })?
        .into())
    }

    async fn publish(&self, subject: &str, _: Bytes) -> anyhow::Result<()> {
        if subject.starts_with("sandbox.lease.released.") {
            self.events.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

#[tokio::test]
async fn terminal_receipts_bind_the_worker_and_epoch_then_refund_once_across_broker_restart() -> TestResult {
    terminal_receipt_scenario(false).await
}

#[tokio::test]
async fn a_targeted_release_retries_failed_usage_finalization_before_completing() -> TestResult {
    terminal_receipt_scenario(true).await
}

async fn terminal_receipt_scenario(fail_usage: bool) -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut keys = serde_json::Map::new();
    let mut worker = |name: &str| -> anyhow::Result<TerminalSigner> {
        let (seed, public) = DispatchSigner::generate_keypair_b64();
        keys.insert(name.to_owned(), serde_json::json!([public]));
        let file = dir.path().join(name);
        std::fs::write(
            &file,
            serde_json::to_vec(&serde_json::json!({"deployment":"test","seed":seed}))?,
        )?;
        Ok(TerminalSigner::load(&file)?)
    };
    let bus = Arc::new(Workers {
        a: worker("owner")?,
        b: worker("other")?,
        mode: Mutex::new(Mode::Offline),
        events: Default::default(),
        simultaneous: tokio::sync::Barrier::new(2),
    });
    let trust = dir.path().join("trust");
    std::fs::write(
        &trust,
        serde_json::to_vec(&serde_json::json!({"deployment":"test","workers":keys}))?,
    )?;
    let usage_store = Arc::new(FallibleUsage::default());
    let core = make_core_with_bus(bus.clone())?
        .with_terminal_trust(Some(TerminalTrust::load(&trust)?))
        .with_usage_store(usage_store.clone());
    let tenant = TenantId::new("owner-tenant")?;
    let GetTenantUsageResponse::Usage { usage: baseline } = core
        .handle_get_tenant_usage(GetTenantUsageRequest { tenant: tenant.clone() })
        .await
    else {
        return Err("tenant usage baseline should succeed".into());
    };
    assert_eq!(baseline, TenantUsage::default());
    for id in ["owner", "other"] {
        let mut record = running_source_record(&tenant, &LeaseId::new(id))?;
        record.provider = ProviderKind::DarwinVm;
        record.worker_id = Some(WorkerId::new(id)?);
        record.epoch = Some(LeaseEpoch::FIRST);
        let key = LeaseRequestKey::new(id)?;
        record.dispatch_attempt = Some(LeaseDispatchAttempt {
            required_cpu_time_limit: Default::default(),
            id: DispatchAttemptId::new(format!("attempt-{id}"))?,
            epoch: record.epoch,
            idempotency_key: key.clone(),
            accounting: LeaseAccounting::Tenant,
            cleanup_reason: None,
            sandbox_lost: false,
            cleanup_started_at: None,
            pending_dispatch: None,
        });
        core.quota
            .reserve_attempt(&BrokerCore::attempt_reservation(&record)?, &core.quota_limits())
            .await
            .map_err(|err| format!("{err:?}"))?;
        let mut pending = record.clone();
        pending.status = LeaseStatus::Pending;
        assert!(core.idempotency.begin_attempt(&tenant, &key, &pending).await?);
        assert!(
            core.idempotency
                .replace_attempt(&tenant, &key, &pending, &record)
                .await?
        );
        core.active_leases.put(&record).await?;
    }
    for mode in [Mode::Offline, Mode::Foreign, Mode::Stale] {
        *lock(&bus.mode) = mode;
        core.reconcile_expired_leases().await;
        assert_eq!(core.quota.active_lease_count(&tenant).await?, 2);
        assert!(
            core.active_leases
                .all()
                .await?
                .iter()
                .all(|r| r.status == LeaseStatus::Running)
        );
    }
    *lock(&bus.mode) = Mode::LoseCleanup;
    core.reconcile_expired_leases().await;
    assert_eq!(core.quota.active_lease_count(&tenant).await?, 2);
    assert_eq!(
        core.active_leases
            .get(&LeaseId::new("owner"))
            .await?
            .ok_or("owner lease record missing")?
            .status,
        LeaseStatus::Cancelling
    );
    let mut restarted = make_core_with_bus(bus.clone())?.with_terminal_trust(Some(TerminalTrust::load(&trust)?));
    restarted.quota = core.quota;
    restarted.active_leases = core.active_leases;
    restarted.idempotency = core.idempotency;
    restarted.usage = core.usage;
    *lock(&bus.mode) = Mode::Confirm;
    if fail_usage {
        usage_store.fail.store(true, Ordering::SeqCst);
        let outcome = restarted
            .handle_cancel(LeaseId::new("owner"), LeaseReleasedReason::Expired)
            .await;
        assert!(
            matches!(
                outcome,
                Err(super::super::lease_release_error::LeaseReleaseError::Dispatch(
                    DispatchTransactionError::Usage(UsageStoreError::RetriesExhausted)
                ))
            ),
            "failed usage write must return the typed settlement error"
        );
        assert_eq!(
            restarted
                .active_leases
                .get(&LeaseId::new("owner"))
                .await?
                .ok_or("cancelling owner record missing")?
                .status,
            LeaseStatus::Cancelling
        );
        assert_eq!(restarted.quota.active_lease_count(&tenant).await?, 2);
        assert_eq!(bus.events.load(Ordering::SeqCst), 0);
        usage_store.fail.store(false, Ordering::SeqCst);
    }
    for _ in 0..2 {
        restarted.reconcile_expired_leases().await;
    }
    let released = restarted
        .active_leases
        .get(&LeaseId::new("owner"))
        .await?
        .ok_or("released owner record missing")?;
    assert_eq!(released.status, LeaseStatus::Released);
    assert_eq!(
        released
            .dispatch_attempt
            .ok_or("released dispatch attempt missing")?
            .cleanup_reason,
        Some(LeaseReleasedReason::Failed)
    );
    assert_eq!(
        restarted
            .active_leases
            .get(&LeaseId::new("other"))
            .await?
            .ok_or("other lease record missing")?
            .status,
        LeaseStatus::Running
    );
    assert_eq!(restarted.quota.active_lease_count(&tenant).await?, 1);
    assert_eq!(bus.events.load(Ordering::SeqCst), 1);
    *lock(&bus.mode) = Mode::Duplicate;
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            restarted.reconcile_expired_leases(),
            restarted.reconcile_expired_leases()
        );
    })
    .await?;
    assert_eq!(restarted.quota.active_lease_count(&tenant).await?, 0);
    assert_eq!(bus.events.load(Ordering::SeqCst), 2);
    let mut ended_times = Vec::new();
    for id in ["owner", "other"] {
        let usage = usage_of(
            restarted
                .handle_get_lease_usage(GetLeaseUsageRequest {
                    tenant: tenant.clone(),
                    lease_id: LeaseId::new(id),
                })
                .await,
        )?;
        assert_eq!(usage.status, LeaseStatus::Released);
        assert!(usage.ended_at.is_some(), "terminal receipt must finalize {id} usage");
        ended_times.push((id, usage.ended_at));
    }
    let GetTenantUsageResponse::Usage { usage } = restarted
        .handle_get_tenant_usage(GetTenantUsageRequest { tenant: tenant.clone() })
        .await
    else {
        return Err("settled tenant usage should succeed".into());
    };
    assert_eq!(usage.live_leases, 0);
    assert_eq!(usage.ended_leases, 2);
    let GetAccountLimitsResponse::Limits { limits } = restarted
        .handle_get_account_limits(GetAccountLimitsRequest { tenant: tenant.clone() })
        .await
    else {
        return Err("settled account limits should succeed".into());
    };
    assert_eq!(limits.active_leases, 0);
    restarted.reconcile_expired_leases().await;
    for replace_usage in [false, true] {
        if replace_usage {
            restarted.usage = Arc::new(InMemoryLeaseUsageStore::new());
            restarted.reconcile_expired_leases().await;
        }
        for (id, ended_at) in &ended_times {
            let usage = usage_of(
                restarted
                    .handle_get_lease_usage(GetLeaseUsageRequest {
                        tenant: tenant.clone(),
                        lease_id: LeaseId::new(*id),
                    })
                    .await,
            )?;
            assert_eq!(usage.ended_at, *ended_at);
        }
        assert_eq!(restarted.quota.active_lease_count(&tenant).await?, 0);
        assert_eq!(bus.events.load(Ordering::SeqCst), 2);
    }
    Ok(())
}
