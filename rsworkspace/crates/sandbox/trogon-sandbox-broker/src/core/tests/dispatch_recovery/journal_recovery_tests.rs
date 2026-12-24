use super::*;
use trogon_sandbox_contract::{
    CapabilityNeed, DispatchAttemptId, IdleAction, IdlePolicy, IdleStage, LeaseEpoch, LeaseTtl,
};

struct CountingAssignmentBus {
    dispatches: AtomicU32,
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for CountingAssignmentBus {
    async fn request(&self, subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        crate::bus::BrokerBus::request(&E2bAssignmentBus, subject, payload).await
    }

    async fn publish(&self, subject: &str, payload: Bytes) -> anyhow::Result<()> {
        crate::bus::BrokerBus::publish(&E2bAssignmentBus, subject, payload).await
    }
}

/// The denial for a retry whose key already created `record`'s ended lease.
fn key_spent(record: &LeaseRecord) -> LeaseResponse {
    LeaseResponse::Denied(LeaseError::IdempotencyKeyLeaseEnded {
        lease_id: record.lease_id.clone(),
    })
}

struct OrdinaryJournalFixture {
    core: BrokerCore,
    bus: Arc<CountingAssignmentBus>,
    request: LeaseRequest,
    journal: LeaseRecord,
}

impl OrdinaryJournalFixture {
    async fn new() -> anyhow::Result<Self> {
        Self::with_store(Arc::new(InMemoryActiveLeaseStore::new())).await
    }

    async fn with_store(active: Arc<dyn ActiveLeaseStore>) -> anyhow::Result<Self> {
        Self::configured(active, LeaseTtl::Bounded).await
    }

    async fn configured(active: Arc<dyn ActiveLeaseStore>, ttl: LeaseTtl) -> anyhow::Result<Self> {
        let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
        let mut profile = default_capability_profile();
        profile.provider = ProviderKind::E2b;
        let mut heartbeat = worker_heartbeat("assigned-e2b-worker", ProviderKind::E2b, profile)?;
        heartbeat.supports_lease_epoch = CapabilitySupport::Supported;
        heartbeat.dispatch_protocol = trogon_sandbox_contract::WorkerDispatchProtocol::TargetedV1;
        registry.inject(heartbeat).await;
        let mut core = make_core_with_registry(mock_provider_response()?, registry, false)?;
        if ttl.is_unbounded() {
            core = core.with_lifetime_policy(LifetimePolicy {
                allow_no_ttl: true,
                max_lease_lifetime_seconds: 3600,
            });
        }
        let bus = Arc::new(CountingAssignmentBus {
            dispatches: AtomicU32::new(0),
        });
        core.bus = bus.clone();
        core.active_leases = active;
        let mut request = edit_request_spec(make_request(vec![ProviderKind::E2b])?, |parts| {
            parts.workspace = WorkspaceSource::empty();
            parts.no_ttl = ttl;
            if ttl.is_unbounded() {
                parts.idle_timeout_seconds = NonZeroU32::new(60);
            }
        })?;
        request.required_capabilities = None;
        let response = core.handle_lease_request(request.clone()).await;
        let LeaseResponse::Granted(granted) = response else {
            anyhow::bail!("ordinary targeted create fixture was denied: {response:?}");
        };
        let journal = core
            .idempotency
            .get_attempt(&request.tenant, &request.idempotency_key)
            .await?
            .ok_or_else(|| anyhow::anyhow!("initial targeted create has no journal"))?;
        let active = core
            .active_leases
            .get(&granted.lease_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("initial targeted create has no active record"))?;
        assert_eq!(active, journal);
        assert_eq!(journal.status, LeaseStatus::Running);
        assert_eq!(
            journal.worker_id.as_ref().map(|worker| worker.as_str()),
            Some("assigned-e2b-worker")
        );
        assert!(journal.dispatch_attempt.is_some() && journal.epoch.is_some());
        assert!(request.required_capabilities.is_none());
        assert_eq!(request.spec.workspace(), &WorkspaceSource::empty());
        assert_eq!(bus.dispatches.load(Ordering::SeqCst), 1);
        Ok(Self {
            core,
            bus,
            request,
            journal,
        })
    }

    async fn retry_preserving(&self, expected_active: &LeaseRecord) -> anyhow::Result<LeaseResponse> {
        let response = self.core.handle_lease_request(self.request.clone()).await;
        let current = self
            .core
            .active_leases
            .get(&self.journal.lease_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("retry removed the active record"))?;
        assert_eq!(
            &current, expected_active,
            "ordinary retry changed the full active record"
        );
        let journal = self
            .core
            .idempotency
            .get_attempt(&self.request.tenant, &self.request.idempotency_key)
            .await?
            .ok_or_else(|| anyhow::anyhow!("retry removed the original journal"))?;
        assert_eq!(journal, self.journal, "ordinary retry changed the journal");
        assert_eq!(
            self.bus.dispatches.load(Ordering::SeqCst),
            1,
            "retry redispatched a create"
        );
        Ok(response)
    }
}

#[derive(Clone, Copy, Debug)]
enum ActiveChange {
    Released,
    SandboxLost,
    CpuAdmissionChanged,
    DifferentSandbox,
    CleanupReason,
    CleanupStartedAt,
    CleanupReasonAndStartedAt,
    DifferentWorker,
    DifferentAttempt,
    DifferentEpoch,
    NewerActivity,
    ExtendedDeadline,
    UpdatedIdlePolicy,
}

impl ActiveChange {
    fn apply(self, original: &LeaseRecord) -> anyhow::Result<LeaseRecord> {
        let mut active = original.clone();
        match self {
            Self::Released => active.status = LeaseStatus::Released,
            Self::SandboxLost => {
                active
                    .dispatch_attempt
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("missing attempt"))?
                    .sandbox_lost = true
            }
            Self::CpuAdmissionChanged => {
                active
                    .dispatch_attempt
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("missing attempt"))?
                    .required_cpu_time_limit = CapabilityNeed::Required
            }
            Self::DifferentSandbox => active.sandbox_id = "replacement-sandbox".into(),
            Self::CleanupReason | Self::CleanupStartedAt | Self::CleanupReasonAndStartedAt => {
                let attempt = active
                    .dispatch_attempt
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("missing attempt"))?;
                if matches!(self, Self::CleanupReason | Self::CleanupReasonAndStartedAt) {
                    attempt.cleanup_reason = Some(LeaseReleasedReason::Cancelled);
                }
                if matches!(self, Self::CleanupStartedAt | Self::CleanupReasonAndStartedAt) {
                    attempt.cleanup_started_at = Some(original.created_at + Duration::from_secs(1));
                }
            }
            Self::DifferentWorker => active.worker_id = Some(WorkerId::new("replacement-worker")?),
            Self::DifferentAttempt => {
                let replacement = DispatchAttemptId::new("replacement-attempt")?;
                active
                    .dispatch_attempt
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("missing attempt"))?
                    .id = replacement.clone();
                if let Some(reservation) = active.quota_reservation.as_mut() {
                    reservation.attempt_id = replacement;
                }
            }
            Self::DifferentEpoch => {
                let epoch = LeaseEpoch::new(original.epoch.ok_or_else(|| anyhow::anyhow!("missing epoch"))?.get() + 1)?;
                active.epoch = Some(epoch);
                active
                    .dispatch_attempt
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("missing attempt"))?
                    .epoch = Some(epoch);
            }
            Self::NewerActivity => {
                active.last_activity_at =
                    Some(original.last_activity_at.unwrap_or(original.created_at) + Duration::from_secs(1));
            }
            Self::ExtendedDeadline => active.deadline += Duration::from_secs(120),
            Self::UpdatedIdlePolicy => {
                let policy = IdlePolicy::new(vec![IdleStage {
                    after_seconds: NonZeroU32::new(120).ok_or_else(|| anyhow::anyhow!("zero idle stage"))?,
                    action: IdleAction::Release,
                }])?;
                active.spec = with_spec_parts(active.spec, |parts| {
                    parts.idle_timeout_seconds = None;
                    parts.idle_policy = Some(policy);
                })?;
            }
        }
        assert_ne!(active, *original);
        Ok(active)
    }
}

async fn assert_newer_active_record_survives_retry(change: ActiveChange) -> TestResult {
    assert_current_record_survives_retry(OrdinaryJournalFixture::new().await?, change).await
}

async fn assert_current_record_survives_retry(fixture: OrdinaryJournalFixture, change: ActiveChange) -> TestResult {
    let active = change.apply(&fixture.journal)?;
    fixture.core.active_leases.put(&active).await?;
    assert_eq!(
        fixture.core.active_leases.get(&active.lease_id).await?.as_ref(),
        Some(&active)
    );
    let response = fixture.retry_preserving(&active).await?;
    match change {
        ActiveChange::Released
        | ActiveChange::CleanupReason
        | ActiveChange::CleanupStartedAt
        | ActiveChange::CleanupReasonAndStartedAt => {
            assert_eq!(
                response,
                key_spent(&active),
                "a retry of an ended lease must say its key is spent: {change:?}"
            );
        }
        ActiveChange::SandboxLost
        | ActiveChange::CpuAdmissionChanged
        | ActiveChange::DifferentSandbox
        | ActiveChange::DifferentWorker
        | ActiveChange::DifferentAttempt
        | ActiveChange::DifferentEpoch => {
            assert!(
                matches!(response, LeaseResponse::Denied(_)),
                "unsafe ordinary retry granted: {change:?}: {response:?}"
            );
        }
        ActiveChange::NewerActivity | ActiveChange::ExtendedDeadline | ActiveChange::UpdatedIdlePolicy => {
            let LeaseResponse::Granted(granted) = response else {
                return Err(format!("safe ordinary retry denied: {change:?}: {response:?}").into());
            };
            assert_eq!(granted.lease_id, active.lease_id);
            assert_eq!(granted.sandbox_id, active.sandbox_id);
            assert_eq!(granted.provider, active.provider);
            assert_eq!(granted.deadline, active.deadline);
            assert_eq!(granted.created, LeaseCreation::Existing);
        }
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_retry_cannot_revive_a_released_active_assignment() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::Released).await
}

#[tokio::test]
async fn ordinary_retry_cannot_clear_a_running_assignments_cleanup_reason() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::CleanupReason).await
}

#[tokio::test]
async fn ordinary_retry_cannot_clear_a_running_assignments_cleanup_start() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::CleanupStartedAt).await
}

#[tokio::test]
async fn ordinary_retry_cannot_clear_a_running_assignments_complete_cleanup_marker() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::CleanupReasonAndStartedAt).await
}

#[tokio::test]
async fn ordinary_retry_cannot_overwrite_a_distinct_active_worker() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::DifferentWorker).await
}

#[tokio::test]
async fn ordinary_retry_cannot_overwrite_a_distinct_active_attempt() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::DifferentAttempt).await
}

#[tokio::test]
async fn ordinary_retry_cannot_overwrite_a_distinct_active_epoch() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::DifferentEpoch).await
}

#[tokio::test]
async fn ordinary_retry_preserves_newer_active_activity() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::NewerActivity).await
}

#[tokio::test]
async fn ordinary_retry_preserves_an_extended_active_deadline() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::ExtendedDeadline).await
}

#[tokio::test]
async fn ordinary_retry_preserves_an_updated_active_idle_policy() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::UpdatedIdlePolicy).await
}

#[tokio::test]
async fn ordinary_retry_restores_an_absent_active_index_without_redispatch() -> TestResult {
    assert_missing_index_restores(OrdinaryJournalFixture::new().await?).await
}

async fn assert_missing_index_restores(fixture: OrdinaryJournalFixture) -> TestResult {
    assert!(fixture.core.active_leases.delete(&fixture.journal.lease_id).await?);
    assert!(
        fixture
            .core
            .active_leases
            .get(&fixture.journal.lease_id)
            .await?
            .is_none()
    );
    let response = fixture.retry_preserving(&fixture.journal).await?;
    let LeaseResponse::Granted(granted) = response else {
        return Err(format!("valid journal recovery denied: {response:?}").into());
    };
    assert_eq!(granted.lease_id, fixture.journal.lease_id);
    assert_eq!(granted.sandbox_id, fixture.journal.sandbox_id);
    assert_eq!(granted.deadline, fixture.journal.deadline);
    assert_eq!(granted.created, LeaseCreation::Existing);
    Ok(())
}

#[tokio::test]
async fn ordinary_retry_cannot_clear_a_current_lost_sandbox_marker() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::SandboxLost).await
}

#[tokio::test]
async fn ordinary_retry_cannot_acquire_admission_from_projection_only_drift() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::CpuAdmissionChanged).await
}

#[tokio::test]
async fn ordinary_retry_cannot_replay_another_sandbox_for_the_same_assignment() -> TestResult {
    assert_newer_active_record_survives_retry(ActiveChange::DifferentSandbox).await
}

#[derive(Clone, Copy)]
enum JournalStop {
    Released,
    Cleanup,
}

async fn assert_stopped_journal_does_not_overwrite_current_projection(stop: JournalStop) -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let active = fixture.journal.clone();
    match stop {
        JournalStop::Released => fixture.journal.status = LeaseStatus::Released,
        JournalStop::Cleanup => {
            fixture
                .journal
                .dispatch_attempt
                .as_mut()
                .ok_or("missing attempt")?
                .cleanup_reason = Some(LeaseReleasedReason::Cancelled)
        }
    }
    assert!(
        fixture
            .core
            .idempotency
            .replace_attempt(
                &fixture.request.tenant,
                &fixture.request.idempotency_key,
                &active,
                &fixture.journal
            )
            .await?
    );
    let response = fixture.retry_preserving(&active).await?;
    assert_eq!(
        response,
        key_spent(&active),
        "stopped journal granted against a stale running index"
    );
    Ok(())
}

/// #2899: once a released lease leaves the index, a retry of its request
/// must neither put the released record back nor hand the lease out again.
#[tokio::test]
async fn ordinary_retry_of_a_released_lease_gone_from_the_index_reports_the_key_spent() -> TestResult {
    let fixture = OrdinaryJournalFixture::new().await?;
    let mut released = fixture.journal.clone();
    released.status = LeaseStatus::Released;
    assert!(
        fixture
            .core
            .idempotency
            .replace_attempt(
                &fixture.request.tenant,
                &fixture.request.idempotency_key,
                &fixture.journal,
                &released
            )
            .await?
    );
    assert!(fixture.core.active_leases.delete(&released.lease_id).await?);

    let response = fixture.core.handle_lease_request(fixture.request.clone()).await;

    assert_eq!(response, key_spent(&released));
    assert!(
        fixture.core.active_leases.get(&released.lease_id).await?.is_none(),
        "the retry put the released lease back in the index"
    );
    assert_eq!(
        fixture.bus.dispatches.load(Ordering::SeqCst),
        1,
        "the retry dispatched a create"
    );
    Ok(())
}

#[tokio::test]
async fn ordinary_retry_cannot_grant_a_stopped_journal_from_a_stale_running_index() -> TestResult {
    assert_stopped_journal_does_not_overwrite_current_projection(JournalStop::Released).await
}

#[tokio::test]
async fn ordinary_retry_cannot_grant_a_cleanup_journal_from_a_stale_running_index() -> TestResult {
    assert_stopped_journal_does_not_overwrite_current_projection(JournalStop::Cleanup).await
}

async fn nats_fixture(server: &crate::test_support::LocalNats) -> anyhow::Result<OrdinaryJournalFixture> {
    let store = crate::active_lease::NatsKvActiveLeaseStore::new(
        async_nats::jetstream::new(server.client.clone()),
        &format!("ORDINARY_RECOVERY_{}", crate::generated_ulid::generated_ulid()),
    )
    .await?;
    OrdinaryJournalFixture::with_store(Arc::new(store)).await
}

#[tokio::test]
async fn nats_ordinary_retry_preserves_terminal_projection() -> TestResult {
    let server = crate::test_support::LocalNats::start().await;
    assert_current_record_survives_retry(nats_fixture(&server).await?, ActiveChange::Released).await
}

#[tokio::test]
async fn nats_ordinary_retry_preserves_distinct_assignment() -> TestResult {
    let server = crate::test_support::LocalNats::start().await;
    assert_current_record_survives_retry(nats_fixture(&server).await?, ActiveChange::DifferentWorker).await
}

#[tokio::test]
async fn nats_ordinary_retry_restores_missing_index_without_redispatch() -> TestResult {
    let server = crate::test_support::LocalNats::start().await;
    assert_missing_index_restores(nats_fixture(&server).await?).await
}

mod expiry_tests;

mod sweeper_tests;
