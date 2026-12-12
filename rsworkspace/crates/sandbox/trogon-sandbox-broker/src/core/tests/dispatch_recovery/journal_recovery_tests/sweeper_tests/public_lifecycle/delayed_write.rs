use super::*;
use crate::active_lease::ActiveLeaseStoreError;

enum WriteGate {
    PauseReply,
    Unavailable,
}

struct DelayedIndex {
    inner: Arc<dyn ActiveLeaseStore>,
    entered: Notify,
    resume: Notify,
    paused: std::sync::atomic::AtomicBool,
    gate: WriteGate,
}

impl DelayedIndex {
    async fn pause_reply(&self) {
        if !self.paused.swap(true, Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
    }

    fn writable(&self) -> Result<(), ActiveLeaseStoreError> {
        match self.gate {
            WriteGate::PauseReply => Ok(()),
            WriteGate::Unavailable => Err(ActiveLeaseStoreError::nats(std::io::Error::other("index unavailable"))),
        }
    }
}

#[async_trait::async_trait]
impl ActiveLeaseStore for DelayedIndex {
    async fn get_or_insert(&self, record: &LeaseRecord) -> Result<LeaseRecord, ActiveLeaseStoreError> {
        self.inner.get_or_insert(record).await
    }
    async fn put(&self, record: &LeaseRecord) -> Result<(), ActiveLeaseStoreError> {
        self.writable()?;
        self.inner.put(record).await?;
        self.pause_reply().await;
        Ok(())
    }
    async fn get(&self, id: &LeaseId) -> Result<Option<LeaseRecord>, ActiveLeaseStoreError> {
        self.inner.get(id).await
    }
    async fn delete(&self, id: &LeaseId) -> Result<bool, ActiveLeaseStoreError> {
        self.inner.delete(id).await
    }
    async fn all(&self) -> Result<Vec<LeaseRecord>, ActiveLeaseStoreError> {
        self.inner.all().await
    }
    async fn touch(&self, id: &LeaseId, at: SystemTime) -> Result<bool, ActiveLeaseStoreError> {
        self.inner.touch(id, at).await
    }
    async fn replace_if_unchanged(
        &self,
        expected: &LeaseRecord,
        record: &LeaseRecord,
    ) -> Result<bool, ActiveLeaseStoreError> {
        self.writable()?;
        let changed = self.inner.replace_if_unchanged(expected, record).await?;
        if changed {
            self.pause_reply().await;
        }
        Ok(changed)
    }
}

enum FreshnessChange {
    Deadline,
    Activity,
}

async fn assert_sweeper_rechecks_trigger_after_index_reply(change: FreshnessChange) -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let mut due = fixture.journal.clone();
    match change {
        FreshnessChange::Deadline => due.deadline = SystemTime::now() - Duration::from_secs(1),
        FreshnessChange::Activity => {
            due.spec = with_spec_parts(due.spec, |parts| parts.idle_timeout_seconds = NonZeroU32::new(10))?;
            due.created_at = SystemTime::now() - Duration::from_secs(90);
            due.last_activity_at = Some(SystemTime::now() - Duration::from_secs(30));
        }
    }
    assert!(
        fixture
            .core
            .idempotency
            .replace_attempt(&due.tenant, &fixture.request.idempotency_key, &fixture.journal, &due)
            .await?
    );
    let mut stale = due.clone();
    stale.deadline -= Duration::from_secs(1);
    fixture.core.active_leases.put(&stale).await?;
    let index = Arc::new(DelayedIndex {
        inner: fixture.core.active_leases.clone(),
        entered: Notify::new(),
        resume: Notify::new(),
        paused: false.into(),
        gate: WriteGate::PauseReply,
    });
    fixture.core.active_leases = index.clone();
    let core = Arc::new(fixture.core);
    let reconciling = tokio::spawn({
        let core = core.clone();
        async move { core.reconcile_expired_leases().await }
    });
    tokio::time::timeout(Duration::from_secs(5), index.entered.notified()).await?;
    match change {
        FreshnessChange::Deadline => {
            let reply = core
                .handle_extend_lease_timeout(trogon_sandbox_contract::ExtendLeaseTimeoutRequest {
                    lease_id: due.lease_id.clone(),
                    additional_seconds: 120,
                })
                .await;
            assert!(
                matches!(
                    reply,
                    trogon_sandbox_contract::ExtendLeaseTimeoutResponse::Extended { .. }
                ),
                "{reply:?}"
            );
        }
        FreshnessChange::Activity => core.handle_worker_activity(&due.lease_id).await,
    }
    let current = core
        .active_leases
        .get(&due.lease_id)
        .await?
        .ok_or("public update removed lease")?;
    assert_ne!(current, due);
    index.resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), reconciling).await??;
    assert_eq!(
        core.active_leases.get(&due.lease_id).await?,
        Some(current.clone()),
        "stale automatic cleanup ignored a public update after its index guard"
    );
    assert_eq!(
        core.idempotency
            .get_attempt(&due.tenant, &fixture.request.idempotency_key)
            .await?,
        Some(current)
    );
    Ok(())
}

#[tokio::test]
async fn sweeper_rechecks_expiration_after_successful_index_guard() -> TestResult {
    assert_sweeper_rechecks_trigger_after_index_reply(FreshnessChange::Deadline).await
}

#[tokio::test]
async fn sweeper_rechecks_idle_release_after_successful_index_guard() -> TestResult {
    assert_sweeper_rechecks_trigger_after_index_reply(FreshnessChange::Activity).await
}

#[tokio::test]
async fn sweeper_does_not_clean_up_after_index_write_failure() -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let mut expired = fixture.journal.clone();
    expired.deadline = SystemTime::now() - Duration::from_secs(1);
    assert!(
        fixture
            .core
            .idempotency
            .replace_attempt(
                &expired.tenant,
                &fixture.request.idempotency_key,
                &fixture.journal,
                &expired
            )
            .await?
    );
    fixture.core.active_leases = Arc::new(DelayedIndex {
        inner: fixture.core.active_leases.clone(),
        entered: Notify::new(),
        resume: Notify::new(),
        paused: false.into(),
        gate: WriteGate::Unavailable,
    });
    fixture.core.reconcile_expired_leases().await;
    assert_eq!(
        fixture
            .core
            .idempotency
            .get_attempt(&expired.tenant, &fixture.request.idempotency_key)
            .await?,
        Some(expired),
        "sweeper began cleanup despite failed projection write"
    );
    assert_eq!(
        fixture.core.active_leases.get(&fixture.journal.lease_id).await?,
        Some(fixture.journal)
    );
    Ok(())
}
