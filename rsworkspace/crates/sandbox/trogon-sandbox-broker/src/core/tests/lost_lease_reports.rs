use super::*;
use crate::active_lease::{ActiveLeaseStore, ActiveLeaseStoreError};
use crate::idempotency::{IdempotencyStore, IdempotencyStoreError};
use crate::worker_authority::{AuthorityRefusal, respond};
use trogon_sandbox_contract::{
    DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LostLeaseAnswer, LostLeaseOutcome, OwnedLease,
    WorkerAuthorityRequest,
};

/// A core whose worker answers every dispatch and cleanup, with one targeted lease it granted.
async fn granted(bus: Arc<CapturingBus>) -> anyhow::Result<(BrokerCore, LeaseRecord)> {
    let mut core = make_core(mock_provider_response()?)?;
    core.bus = bus;
    let mut request = make_request(vec![ProviderKind::Fly])?;
    request.spec = running_source_record(&request.tenant, &LeaseId::new("template"))?.spec;
    let LeaseResponse::Granted(grant) = core.handle_lease_request(request).await else {
        anyhow::bail!("fixture denied");
    };
    let record = core.active_leases.get(&grant.lease_id).await?.context("lease record")?;
    anyhow::ensure!(record.status == LeaseStatus::Running && record.spec.snapshot_out().is_some());
    Ok((core, record))
}

fn identity_of(record: &LeaseRecord) -> anyhow::Result<LeaseAttemptIdentity> {
    let attempt = record.dispatch_attempt.as_ref().context("dispatch attempt")?;
    Ok(LeaseAttemptIdentity {
        lease_id: record.lease_id.clone(),
        provider: record.provider,
        target: DispatchTarget {
            worker_id: record.worker_id.clone().context("worker")?,
            attempt_id: attempt.id.clone(),
            epoch: attempt.epoch,
        },
    })
}

async fn journal(core: &BrokerCore, record: &LeaseRecord) -> anyhow::Result<LeaseRecord> {
    let key = &record
        .dispatch_attempt
        .as_ref()
        .context("dispatch attempt")?
        .idempotency_key;
    core.idempotency
        .get_attempt(&record.tenant, key)
        .await?
        .context("journaled attempt")
}

/// Rewrites the journaled and indexed lease to `status`, as a verb would.
async fn put_status(core: &BrokerCore, record: &LeaseRecord, status: LeaseStatus) -> anyhow::Result<()> {
    let current = journal(core, record).await?;
    let mut changed = current.clone();
    changed.status = status;
    let key = &record
        .dispatch_attempt
        .as_ref()
        .context("dispatch attempt")?
        .idempotency_key;
    anyhow::ensure!(
        core.idempotency
            .replace_attempt(&record.tenant, key, &current, &changed)
            .await?
    );
    core.active_leases.put(&changed).await?;
    Ok(())
}

fn worker_of(record: &LeaseRecord) -> anyhow::Result<WorkerId> {
    record.worker_id.clone().context("worker")
}

fn released_event(bus: &CapturingBus) -> anyhow::Result<Option<LeaseReleased>> {
    locked(&bus.published)?
        .iter()
        .find(|(subject, _)| subject.starts_with("sandbox.lease.released."))
        .map(|(_, payload)| serde_json::from_slice(payload))
        .transpose()
        .map_err(Into::into)
}

#[tokio::test]
async fn a_running_lease_reported_lost_is_cancelled_then_released_as_failed() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus.clone()).await?;
    let worker = worker_of(&record)?;

    let (outcome, cancelling) = core.report_lost_lease(&worker, &identity_of(&record)?).await;
    assert_eq!(outcome, LostLeaseOutcome::Releasing);
    let cancelling = cancelling.ok_or("a live lease is handed back to finish")?;
    let durable = journal(&core, &record).await?;
    assert_eq!(durable.status, LeaseStatus::Cancelling);
    assert_eq!(
        durable
            .dispatch_attempt
            .as_ref()
            .and_then(|attempt| attempt.cleanup_reason),
        Some(LeaseReleasedReason::Failed)
    );
    assert!(
        core.usage
            .get(&record.tenant, &record.lease_id)
            .await?
            .is_some_and(|usage| usage.ended_at.is_some()),
        "the usage figures stop at the loss"
    );
    assert!(released_event(&bus)?.is_none(), "the reply goes out before the cleanup");

    core.finish_lost_lease(cancelling).await;
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Released);
    let released = released_event(&bus)?.ok_or("release announced")?;
    assert_eq!(released.reason, LeaseReleasedReason::Failed);
    assert_eq!(released.snapshot_out, None, "a lost sandbox has nothing to capture");
    assert_eq!(core.quota.active_lease_count(&record.tenant).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_repeated_report_answers_releasing_without_writing_then_ended() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus).await?;
    let worker = worker_of(&record)?;
    let identity = identity_of(&record)?;
    let (_, cancelling) = core.report_lost_lease(&worker, &identity).await;
    let cancelling = cancelling.ok_or("cancelling record")?;
    let before = journal(&core, &record).await?;

    let (outcome, again) = core.report_lost_lease(&worker, &identity).await;
    assert_eq!((outcome, again.is_none()), (LostLeaseOutcome::Releasing, true));
    assert_eq!(
        journal(&core, &record).await?,
        before,
        "a cancelling lease is not written again"
    );

    core.finish_lost_lease(cancelling).await;
    assert_eq!(
        core.report_lost_lease(&worker, &identity).await.0,
        LostLeaseOutcome::Ended
    );
    Ok(())
}

#[tokio::test]
async fn a_report_that_does_not_match_the_journal_exactly_ends_nothing() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus).await?;
    let worker = worker_of(&record)?;
    let identity = identity_of(&record)?;
    let mut other_attempt = identity.clone();
    other_attempt.target.attempt_id = DispatchAttemptId::new("another-attempt")?;
    let mut other_epoch = identity.clone();
    other_epoch.target.epoch = identity
        .target
        .epoch
        .map(|epoch| epoch.get() + 1)
        .map(trogon_sandbox_contract::LeaseEpoch::new)
        .transpose()?;
    let mut other_provider = identity.clone();
    other_provider.provider = ProviderKind::Modal;
    let mut other_worker = identity.clone();
    other_worker.target.worker_id = WorkerId::new("another-worker")?;

    for (reported, by) in [
        (&other_attempt, &worker),
        (&other_epoch, &worker),
        (&other_provider, &worker),
        (&other_worker, &other_worker.target.worker_id),
    ] {
        assert_eq!(
            core.report_lost_lease(by, reported).await,
            (LostLeaseOutcome::Ended, None),
            "{reported:?}"
        );
    }
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Running);
    Ok(())
}

#[tokio::test]
async fn unrecorded_and_untargeted_leases_are_answered_without_a_write() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus).await?;
    let worker = worker_of(&record)?;
    let mut unknown = identity_of(&record)?;
    unknown.lease_id = LeaseId::new("never-granted");
    assert_eq!(
        core.report_lost_lease(&worker, &unknown).await,
        (LostLeaseOutcome::Unknown, None)
    );

    let mut unjournaled = record.clone();
    unjournaled.lease_id = LeaseId::new("unjournaled");
    if let Some(attempt) = unjournaled.dispatch_attempt.as_mut() {
        attempt.idempotency_key = LeaseRequestKey::new("never-journaled")?;
    }
    core.active_leases.put(&unjournaled).await?;
    assert_eq!(
        core.report_lost_lease(&worker, &identity_of(&unjournaled)?).await,
        (LostLeaseOutcome::Unknown, None)
    );

    let legacy = running_source_record(&record.tenant, &LeaseId::new("legacy"))?;
    core.active_leases.put(&legacy).await?;
    let mut legacy_report = identity_of(&record)?;
    legacy_report.lease_id = legacy.lease_id.clone();
    assert_eq!(
        core.report_lost_lease(&worker, &legacy_report).await,
        (LostLeaseOutcome::Ended, None),
        "a lease with no dispatch attempt is not this worker's attempt"
    );
    Ok(())
}

#[tokio::test]
async fn each_lease_status_gets_its_answer() -> TestResult {
    for (status, outcome, moved) in [
        (LeaseStatus::Pending, LostLeaseOutcome::Releasing, true),
        (LeaseStatus::Paused, LostLeaseOutcome::Releasing, true),
        (LeaseStatus::Suspended, LostLeaseOutcome::Releasing, true),
        (LeaseStatus::Suspending, LostLeaseOutcome::Retry, false),
        (LeaseStatus::Waking, LostLeaseOutcome::Retry, false),
        (LeaseStatus::Failed, LostLeaseOutcome::Ended, false),
        (LeaseStatus::Released, LostLeaseOutcome::Ended, false),
    ] {
        let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
        let (core, record) = granted(bus).await?;
        put_status(&core, &record, status).await?;

        let (answer, cancelling) = core
            .report_lost_lease(&worker_of(&record)?, &identity_of(&record)?)
            .await;
        assert_eq!(answer, outcome, "{status:?}");
        assert_eq!(cancelling.is_some(), moved, "{status:?}");
        let expected = if moved { LeaseStatus::Cancelling } else { status };
        assert_eq!(journal(&core, &record).await?.status, expected, "{status:?}");
    }
    Ok(())
}

/// A journal that cannot be read.
struct JournalOutage;

#[async_trait::async_trait]
impl IdempotencyStore for JournalOutage {
    async fn get(&self, _: &TenantId, _: &str) -> Result<Option<LeaseGranted>, IdempotencyStoreError> {
        Err(IdempotencyStoreError::JournalUnavailable)
    }
    async fn put_if_absent(
        &self,
        _: &TenantId,
        _: &str,
        _: &LeaseGranted,
    ) -> Result<Option<LeaseGranted>, IdempotencyStoreError> {
        Err(IdempotencyStoreError::JournalUnavailable)
    }
    async fn get_attempt(
        &self,
        _: &TenantId,
        _: &LeaseRequestKey,
    ) -> Result<Option<LeaseRecord>, IdempotencyStoreError> {
        Err(IdempotencyStoreError::JournalUnavailable)
    }
}

/// What a [`TamperedJournal`] does with each compare-and-swap.
#[derive(Clone, Copy)]
enum Swap {
    /// It loses, as when another replica moved the lease first.
    Loses,
    /// It is applied, and the reply then takes this long.
    RepliesAfter(Duration),
}

/// A journal that reads normally and tampers with its compare-and-swaps.
struct TamperedJournal {
    journal: Arc<dyn IdempotencyStore>,
    swap: Swap,
}

#[async_trait::async_trait]
impl IdempotencyStore for TamperedJournal {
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
        self.journal.get_attempt(tenant, key).await
    }
    async fn replace_attempt(
        &self,
        tenant: &TenantId,
        key: &LeaseRequestKey,
        expected: &LeaseRecord,
        next: &LeaseRecord,
    ) -> Result<bool, IdempotencyStoreError> {
        match self.swap {
            Swap::Loses => Ok(false),
            Swap::RepliesAfter(delay) => {
                let swapped = self.journal.replace_attempt(tenant, key, expected, next).await;
                tokio::time::sleep(delay).await;
                swapped
            }
        }
    }
}

#[tokio::test]
async fn a_store_failure_or_a_lost_swap_answers_retry() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (mut core, record) = granted(bus).await?;
    let worker = worker_of(&record)?;
    let identity = identity_of(&record)?;
    let journal_store = core.idempotency.clone();

    core.idempotency = Arc::new(TamperedJournal {
        journal: journal_store.clone(),
        swap: Swap::Loses,
    });
    assert_eq!(
        core.report_lost_lease(&worker, &identity).await,
        (LostLeaseOutcome::Retry, None)
    );

    core.idempotency = Arc::new(JournalOutage);
    assert_eq!(
        core.report_lost_lease(&worker, &identity).await,
        (LostLeaseOutcome::Retry, None)
    );

    // The authority answer is still sent: only the lost attempt retries.
    let request = WorkerAuthorityRequest {
        worker_id: worker.clone(),
        lease_ids: vec![record.lease_id.clone()],
        lost: vec![identity.clone()],
    };
    let (response, endings) = respond(&core, core.active_leases.as_ref(), &worker, &request).await;
    let response = response.map_err(|refusal| format!("{refusal:?}"))?;
    assert_eq!(
        response.lost,
        vec![LostLeaseAnswer {
            identity,
            outcome: LostLeaseOutcome::Retry,
        }]
    );
    assert_eq!(
        response.owned,
        vec![OwnedLease {
            lease_id: record.lease_id.clone(),
            epoch: record.epoch,
        }]
    );
    assert!(endings.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_request_naming_another_worker_in_a_lost_attempt_moves_nothing() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus).await?;
    let worker = worker_of(&record)?;
    let mut foreign = identity_of(&record)?;
    foreign.target.worker_id = WorkerId::new("another-worker")?;

    let request = WorkerAuthorityRequest {
        worker_id: worker.clone(),
        lease_ids: Vec::new(),
        lost: vec![identity_of(&record)?, foreign],
    };
    let (response, endings) = respond(&core, core.active_leases.as_ref(), &worker, &request).await;
    assert_eq!(response, Err(AuthorityRefusal::WorkerMismatch));
    assert!(endings.is_empty());
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Running);
    Ok(())
}

#[tokio::test]
async fn a_lost_report_answers_beside_the_owned_leases_and_hands_back_what_it_moved() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus).await?;
    let worker = worker_of(&record)?;
    let identity = identity_of(&record)?;

    let request = WorkerAuthorityRequest {
        worker_id: worker.clone(),
        lease_ids: vec![record.lease_id.clone()],
        lost: vec![identity.clone()],
    };
    let (response, endings) = respond(&core, core.active_leases.as_ref(), &worker, &request).await;
    let response = response.map_err(|refusal| format!("{refusal:?}"))?;
    assert_eq!(
        response.lost,
        vec![LostLeaseAnswer {
            identity,
            outcome: LostLeaseOutcome::Releasing,
        }]
    );
    assert_eq!(
        response.owned.len(),
        1,
        "a cancelling lease is still the worker's until it ends"
    );
    assert_eq!(endings.len(), 1);
    let metrics = core.metrics().gather_text()?;
    assert!(metrics.contains(r#"sandbox_broker_lost_lease_reports_total{outcome="releasing"} 1"#));
    Ok(())
}

#[tokio::test]
async fn a_grant_arriving_after_the_loss_report_cannot_revive_the_lease() -> TestResult {
    let mut core = make_core(mock_provider_response()?)?;
    let bus = Arc::new(GatedReceiptBus {
        entered: Default::default(),
        resume: Default::default(),
    });
    core.bus = bus.clone();
    let core = Arc::new(core);
    let request = make_request(vec![ProviderKind::Fly])?;
    let allocating = tokio::spawn({
        let core = core.clone();
        async move { core.handle_lease_request(request).await }
    });
    tokio::time::timeout(Duration::from_secs(2), bus.entered.notified()).await?;
    let pending = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    assert_eq!(pending.status, LeaseStatus::Pending);

    let (outcome, cancelling) = core
        .report_lost_lease(&worker_of(&pending)?, &identity_of(&pending)?)
        .await;
    assert_eq!(outcome, LostLeaseOutcome::Releasing);
    bus.resume.notify_one();
    let response = tokio::time::timeout(Duration::from_secs(2), allocating).await??;
    assert!(matches!(response, LeaseResponse::Denied(_)), "{response:?}");
    assert_eq!(journal(&core, &pending).await?.status, LeaseStatus::Cancelling);

    core.finish_lost_lease(cancelling.ok_or("cancelling record")?).await;
    assert_eq!(journal(&core, &pending).await?.status, LeaseStatus::Released);
    assert_eq!(core.quota.active_lease_count(&pending.tenant).await?, 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_report_stuck_behind_a_running_cleanup_answers_retry_within_the_budget() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus).await?;
    let worker = worker_of(&record)?;
    let cleanup = core.attempt_lock(&record.lease_id).lock_owned().await;

    let started = tokio::time::Instant::now();
    let request = WorkerAuthorityRequest {
        worker_id: worker.clone(),
        lease_ids: Vec::new(),
        lost: vec![identity_of(&record)?],
    };
    let (response, mut endings) = respond(&core, core.active_leases.as_ref(), &worker, &request).await;
    let response = response.map_err(|refusal| format!("{refusal:?}"))?;
    assert_eq!(response.lost[0].outcome, LostLeaseOutcome::Retry);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the answer beats the worker's request timeout"
    );
    drop(cleanup);
    let ending = endings.pop().ok_or("the report carries on after the reply")?;
    assert!(
        ending.await.is_some(),
        "the lease still running once the cleanup lets go is ended"
    );
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Cancelling);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_report_that_outlasts_the_budget_after_its_move_still_cleans_up() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (mut core, record) = granted(bus).await?;
    core.idempotency = Arc::new(TamperedJournal {
        journal: core.idempotency.clone(),
        swap: Swap::RepliesAfter(Duration::from_secs(10)),
    });
    let worker = worker_of(&record)?;
    let request = WorkerAuthorityRequest {
        worker_id: worker.clone(),
        lease_ids: Vec::new(),
        lost: vec![identity_of(&record)?],
    };

    let (response, mut endings) = respond(&core, core.active_leases.as_ref(), &worker, &request).await;
    let response = response.map_err(|refusal| format!("{refusal:?}"))?;
    assert_eq!(response.lost[0].outcome, LostLeaseOutcome::Retry);
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Cancelling);

    let ending = endings.pop().ok_or("the report carries on after the reply")?;
    let cancelling = ending.await.ok_or("the moved lease is handed back to finish")?;
    assert!(
        core.usage
            .get(&record.tenant, &record.lease_id)
            .await?
            .is_some_and(|usage| usage.ended_at.is_some()),
        "the usage figures stop at the loss"
    );
    core.finish_lost_lease(cancelling).await;
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Released);
    Ok(())
}

#[tokio::test]
async fn a_suspended_lease_reported_lost_is_released_as_failed() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus.clone()).await?;
    put_status(&core, &record, LeaseStatus::Suspended).await?;

    let (outcome, cancelling) = core
        .report_lost_lease(&worker_of(&record)?, &identity_of(&record)?)
        .await;
    assert_eq!(outcome, LostLeaseOutcome::Releasing);
    core.finish_lost_lease(cancelling.ok_or("cancelling record")?).await;
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Released);
    let released = released_event(&bus)?.ok_or("release announced")?;
    assert_eq!(released.reason, LeaseReleasedReason::Failed);
    assert_eq!(released.snapshot_out, None);
    assert_eq!(core.quota.active_lease_count(&record.tenant).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_failed_release_of_a_lease_nobody_lost_still_captures_its_snapshot() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus.clone()).await?;

    core.cancel_targeted(&record, CancelIntent::Release, LeaseReleasedReason::Failed)
        .await?;
    let released = released_event(&bus)?.ok_or("release announced")?;
    assert_eq!(released.reason, LeaseReleasedReason::Failed);
    assert_eq!(released.snapshot_out.as_ref(), record.spec.snapshot_out());
    Ok(())
}

/// An index that reads normally and refuses its first write.
struct IndexWriteFails {
    index: Arc<dyn ActiveLeaseStore>,
    failed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl ActiveLeaseStore for IndexWriteFails {
    async fn get_or_insert(&self, record: &LeaseRecord) -> Result<LeaseRecord, ActiveLeaseStoreError> {
        if let Some(current) = self.index.get(&record.lease_id).await? {
            return Ok(current);
        }
        if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(ActiveLeaseStoreError::nats(std::io::Error::other("kv unavailable")));
        }
        self.index.get_or_insert(record).await
    }
    async fn put(&self, record: &LeaseRecord) -> Result<(), ActiveLeaseStoreError> {
        if !self.failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(ActiveLeaseStoreError::nats(std::io::Error::other("kv unavailable")));
        }
        self.index.put(record).await
    }
    async fn get(&self, lease_id: &LeaseId) -> Result<Option<LeaseRecord>, ActiveLeaseStoreError> {
        self.index.get(lease_id).await
    }
    async fn delete(&self, lease_id: &LeaseId) -> Result<bool, ActiveLeaseStoreError> {
        self.index.delete(lease_id).await
    }
    async fn all(&self) -> Result<Vec<LeaseRecord>, ActiveLeaseStoreError> {
        self.index.all().await
    }
    async fn touch(&self, lease_id: &LeaseId, at: SystemTime) -> Result<bool, ActiveLeaseStoreError> {
        self.index.touch(lease_id, at).await
    }
    async fn replace_if_unchanged(
        &self,
        expected: &LeaseRecord,
        record: &LeaseRecord,
    ) -> Result<bool, ActiveLeaseStoreError> {
        self.index.replace_if_unchanged(expected, record).await
    }
}

#[tokio::test]
async fn a_move_whose_index_write_fails_is_still_cleaned_up() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (mut core, record) = granted(bus).await?;
    core.active_leases = Arc::new(IndexWriteFails {
        index: core.active_leases.clone(),
        failed: Default::default(),
    });

    let (outcome, cancelling) = core
        .report_lost_lease(&worker_of(&record)?, &identity_of(&record)?)
        .await;
    assert_eq!(outcome, LostLeaseOutcome::Releasing);
    core.finish_lost_lease(cancelling.ok_or("the moved lease is handed back to finish")?)
        .await;
    assert_eq!(journal(&core, &record).await?.status, LeaseStatus::Released);
    let indexed = core.active_leases.get(&record.lease_id).await?;
    assert_eq!(indexed.map(|indexed| indexed.status), Some(LeaseStatus::Released));
    Ok(())
}

#[tokio::test]
async fn a_repeated_report_stamps_the_usage_an_interrupted_one_left_open() -> TestResult {
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    let (core, record) = granted(bus).await?;
    let attempt = record.dispatch_attempt.as_ref().context("dispatch attempt")?;
    let current = journal(&core, &record).await?;
    core.journal_cancelling(&current, &attempt.idempotency_key, LeaseReleasedReason::Failed, true)
        .await?;

    let (outcome, cancelling) = core
        .report_lost_lease(&worker_of(&record)?, &identity_of(&record)?)
        .await;
    assert_eq!((outcome, cancelling), (LostLeaseOutcome::Releasing, None));
    assert!(
        core.usage
            .get(&record.tenant, &record.lease_id)
            .await?
            .is_some_and(|usage| usage.ended_at.is_some())
    );
    Ok(())
}
