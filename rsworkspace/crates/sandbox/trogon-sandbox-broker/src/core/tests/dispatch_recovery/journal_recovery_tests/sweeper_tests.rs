use super::*;
use crate::idempotency::{IdempotencyStore, IdempotencyStoreError};

struct AdvancingJournal {
    journal: Arc<dyn IdempotencyStore>,
    active: Arc<dyn ActiveLeaseStore>,
    next: Option<LeaseRecord>,
    changed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl IdempotencyStore for AdvancingJournal {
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
        if !self.changed.swap(true, Ordering::SeqCst) {
            let before = observed.as_ref().ok_or(IdempotencyStoreError::ExpectedAttemptMissing)?;
            match &self.next {
                Some(next) => {
                    if crate::core::dispatch_transaction::same_assignment(before, next) {
                        assert!(self.journal.replace_attempt(tenant, key, before, next).await?);
                    }
                    let written = self.active.put(next).await;
                    assert!(matches!(&written, Ok(())), "{written:?}");
                }
                None => {
                    let removed = self.active.delete(&before.lease_id).await;
                    assert!(matches!(&removed, Ok(true)), "{removed:?}");
                }
            }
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

async fn assert_sweeper_preserves_concurrent_change(change: Option<ActiveChange>) -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let next = change.map(|change| change.apply(&fixture.journal)).transpose()?;
    let mut stale = fixture.journal.clone();
    stale.deadline -= Duration::from_secs(1);
    fixture.core.active_leases.put(&stale).await?;
    fixture.core.idempotency = Arc::new(AdvancingJournal {
        journal: fixture.core.idempotency.clone(),
        active: fixture.core.active_leases.clone(),
        next: next.clone(),
        changed: false.into(),
    });
    fixture.core.reconcile_expired_leases().await;
    assert_eq!(
        fixture.core.active_leases.get(&stale.lease_id).await?,
        next,
        "sweeper replaced a record committed after its journal read"
    );
    assert_eq!(
        fixture.bus.dispatches.load(Ordering::SeqCst),
        1,
        "sweep dispatched against a stale view"
    );
    Ok(())
}

#[tokio::test]
async fn sweeper_preserves_concurrently_released_projection() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::Released)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_cleanup_reason() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::CleanupReason)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_cleanup_started_at() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::CleanupStartedAt)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_activity() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::NewerActivity)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_deadline_extension() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::ExtendedDeadline)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_policy_change() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::UpdatedIdlePolicy)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_worker_assignment() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::DifferentWorker)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_attempt_assignment() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::DifferentAttempt)).await
}

#[tokio::test]
async fn sweeper_preserves_concurrent_epoch_assignment() -> TestResult {
    assert_sweeper_preserves_concurrent_change(Some(ActiveChange::DifferentEpoch)).await
}

#[tokio::test]
async fn sweeper_does_not_recreate_a_concurrently_deleted_projection() -> TestResult {
    assert_sweeper_preserves_concurrent_change(None).await
}

struct StampFailureJournal(Arc<dyn IdempotencyStore>);

#[async_trait::async_trait]
impl IdempotencyStore for StampFailureJournal {
    async fn get(&self, tenant: &TenantId, key: &str) -> Result<Option<LeaseGranted>, IdempotencyStoreError> {
        self.0.get(tenant, key).await
    }

    async fn put_if_absent(
        &self,
        tenant: &TenantId,
        key: &str,
        response: &LeaseGranted,
    ) -> Result<Option<LeaseGranted>, IdempotencyStoreError> {
        self.0.put_if_absent(tenant, key, response).await
    }

    async fn get_attempt(
        &self,
        tenant: &TenantId,
        key: &LeaseRequestKey,
    ) -> Result<Option<LeaseRecord>, IdempotencyStoreError> {
        self.0.get_attempt(tenant, key).await
    }

    async fn replace_attempt(
        &self,
        _tenant: &TenantId,
        _key: &LeaseRequestKey,
        _expected: &LeaseRecord,
        _next: &LeaseRecord,
    ) -> Result<bool, IdempotencyStoreError> {
        Err(IdempotencyStoreError::JournalCasUnavailable)
    }
}

#[tokio::test]
async fn sweeper_preserves_public_worker_activity_when_journal_stamp_fails() -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let mut idle = fixture.journal.clone();
    idle.spec = with_spec_parts(idle.spec, |parts| {
        parts.idle_timeout_seconds = NonZeroU32::new(60);
    })?;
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
    let journal = fixture.core.idempotency.clone();
    fixture.core.idempotency = Arc::new(StampFailureJournal(journal.clone()));
    fixture.core.handle_worker_activity(&idle.lease_id).await;
    let stamped = fixture
        .core
        .active_leases
        .get(&idle.lease_id)
        .await?
        .ok_or("activity removed lease")?;
    assert!(stamped.last_activity_at > idle.last_activity_at);
    assert_eq!(
        journal
            .get_attempt(&idle.tenant, &fixture.request.idempotency_key)
            .await?,
        Some(idle)
    );
    fixture.core.reconcile_expired_leases().await;
    assert_eq!(
        fixture.core.active_leases.get(&stamped.lease_id).await?,
        Some(stamped),
        "public worker activity was lost after a best-effort journal failure"
    );
    Ok(())
}

mod public_lifecycle;
