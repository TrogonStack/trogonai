use super::*;
use tokio::sync::Notify;
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse};

struct PausingJournal {
    journal: Arc<dyn IdempotencyStore>,
    entered: Notify,
    resume: Notify,
    paused: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl IdempotencyStore for PausingJournal {
    async fn get(&self, tenant: &TenantId, key: &str) -> Result<Option<LeaseGranted>, IdempotencyStoreError> {
        self.journal.get(tenant, key).await
    }

    async fn put_if_absent(
        &self,
        tenant: &TenantId,
        key: &str,
        response: &LeaseGranted,
    ) -> Result<Option<LeaseGranted>, IdempotencyStoreError> {
        self.journal.put_if_absent(tenant, key, response).await
    }

    async fn get_attempt(
        &self,
        tenant: &TenantId,
        key: &LeaseRequestKey,
    ) -> Result<Option<LeaseRecord>, IdempotencyStoreError> {
        let observed = self.journal.get_attempt(tenant, key).await?;
        if !self.paused.swap(true, Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        Ok(observed)
    }

    async fn replace_attempt(
        &self,
        tenant: &TenantId,
        key: &LeaseRequestKey,
        expected: &LeaseRecord,
        next: &LeaseRecord,
    ) -> Result<bool, IdempotencyStoreError> {
        self.journal.replace_attempt(tenant, key, expected, next).await
    }
}

struct ConfirmingCleanupBus;

#[async_trait::async_trait]
impl crate::bus::BrokerBus for ConfirmingCleanupBus {
    async fn request(&self, _subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        let request: ProviderCleanupRequest = serde_json::from_slice(&payload)?;
        Ok(serde_json::to_vec(&ProviderCleanupResponse::Cleaned {
            identity: request.identity,
            intent: request.intent,
        })?
        .into())
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

enum CleanupOutcome {
    Confirmed,
    Unconfirmed,
}

async fn assert_sweeper_does_not_undo_public_cancel(outcome: CleanupOutcome) -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let mut stale = fixture.journal.clone();
    stale.deadline -= Duration::from_secs(1);
    fixture.core.active_leases.put(&stale).await?;
    let journal = Arc::new(PausingJournal {
        journal: fixture.core.idempotency.clone(),
        entered: Notify::new(),
        resume: Notify::new(),
        paused: false.into(),
    });
    fixture.core.idempotency = journal.clone();
    if matches!(outcome, CleanupOutcome::Confirmed) {
        fixture.core.bus = Arc::new(ConfirmingCleanupBus);
    }
    let core = Arc::new(fixture.core);
    let reconciling = tokio::spawn({
        let core = core.clone();
        async move { core.reconcile_expired_leases().await }
    });
    tokio::time::timeout(Duration::from_secs(5), journal.entered.notified()).await?;
    let cancelled = core
        .handle_cancel(stale.lease_id.clone(), LeaseReleasedReason::Cancelled)
        .await;
    let expected_status = match outcome {
        CleanupOutcome::Confirmed => {
            cancelled?;
            LeaseStatus::Released
        }
        CleanupOutcome::Unconfirmed => {
            assert!(cancelled.is_err());
            LeaseStatus::Cancelling
        }
    };
    let committed = core
        .active_leases
        .get(&stale.lease_id)
        .await?
        .ok_or("cancel removed active record")?;
    assert_eq!(committed.status, expected_status);
    assert_eq!(
        journal
            .journal
            .get_attempt(&stale.tenant, &fixture.request.idempotency_key)
            .await?,
        Some(committed.clone())
    );
    journal.resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), reconciling).await??;
    assert_eq!(
        core.active_leases.get(&stale.lease_id).await?,
        Some(committed),
        "sweeper undid a public cancellation committed after its journal read"
    );
    Ok(())
}

#[tokio::test]
async fn sweeper_cannot_undo_a_public_completed_cancel() -> TestResult {
    assert_sweeper_does_not_undo_public_cancel(CleanupOutcome::Confirmed).await
}

#[tokio::test]
async fn sweeper_cannot_undo_a_public_unconfirmed_cancel() -> TestResult {
    assert_sweeper_does_not_undo_public_cancel(CleanupOutcome::Unconfirmed).await
}

#[tokio::test]
async fn sweeper_does_not_expire_a_publicly_extended_unchanged_projection() -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let mut expired = fixture.journal.clone();
    expired.deadline = SystemTime::now() - Duration::from_secs(1);
    assert!(
        fixture
            .core
            .idempotency
            .replace_attempt(
                &fixture.request.tenant,
                &fixture.request.idempotency_key,
                &fixture.journal,
                &expired
            )
            .await?
    );
    fixture.core.active_leases.put(&expired).await?;
    let journal = Arc::new(PausingJournal {
        journal: fixture.core.idempotency.clone(),
        entered: Notify::new(),
        resume: Notify::new(),
        paused: false.into(),
    });
    fixture.core.idempotency = journal.clone();
    let core = Arc::new(fixture.core);
    let reconciling = tokio::spawn({
        let core = core.clone();
        async move { core.reconcile_expired_leases().await }
    });
    tokio::time::timeout(Duration::from_secs(5), journal.entered.notified()).await?;
    let extended = core
        .handle_extend_lease_timeout(trogon_sandbox_contract::ExtendLeaseTimeoutRequest {
            lease_id: expired.lease_id.clone(),
            additional_seconds: 120,
        })
        .await;
    assert!(
        matches!(
            extended,
            trogon_sandbox_contract::ExtendLeaseTimeoutResponse::Extended { .. }
        ),
        "{extended:?}"
    );
    let current = core
        .active_leases
        .get(&expired.lease_id)
        .await?
        .ok_or("extension removed active lease")?;
    assert!(current.deadline > SystemTime::now());
    journal.resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), reconciling).await??;
    assert_eq!(
        core.active_leases.get(&expired.lease_id).await?,
        Some(current.clone()),
        "stale equality path expired an extended lease"
    );
    assert_eq!(
        journal
            .journal
            .get_attempt(&expired.tenant, &fixture.request.idempotency_key)
            .await?,
        Some(current)
    );
    Ok(())
}

#[tokio::test]
async fn sweeper_does_not_idle_release_a_publicly_touched_unchanged_projection() -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let mut idle = fixture.journal.clone();
    idle.spec = with_spec_parts(idle.spec, |parts| parts.idle_timeout_seconds = NonZeroU32::new(10))?;
    idle.created_at = SystemTime::now() - Duration::from_secs(90);
    idle.last_activity_at = Some(SystemTime::now() - Duration::from_secs(30));
    assert!(
        fixture
            .core
            .idempotency
            .replace_attempt(
                &fixture.request.tenant,
                &fixture.request.idempotency_key,
                &fixture.journal,
                &idle
            )
            .await?
    );
    fixture.core.active_leases.put(&idle).await?;
    let journal = Arc::new(PausingJournal {
        journal: fixture.core.idempotency.clone(),
        entered: Notify::new(),
        resume: Notify::new(),
        paused: false.into(),
    });
    fixture.core.idempotency = journal.clone();
    let core = Arc::new(fixture.core);
    let reconciling = tokio::spawn({
        let core = core.clone();
        async move { core.reconcile_expired_leases().await }
    });
    tokio::time::timeout(Duration::from_secs(5), journal.entered.notified()).await?;
    core.handle_worker_activity(&idle.lease_id).await;
    let current = core
        .active_leases
        .get(&idle.lease_id)
        .await?
        .ok_or("activity removed active lease")?;
    assert!(current.last_activity_at > idle.last_activity_at);
    journal.resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), reconciling).await??;
    assert_eq!(
        core.active_leases.get(&idle.lease_id).await?,
        Some(current.clone()),
        "stale equality path idle-released an active lease"
    );
    assert_eq!(
        journal
            .journal
            .get_attempt(&idle.tenant, &fixture.request.idempotency_key)
            .await?,
        Some(current)
    );
    Ok(())
}

mod delayed_write;
