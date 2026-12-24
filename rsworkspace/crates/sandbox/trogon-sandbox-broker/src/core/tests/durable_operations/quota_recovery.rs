use super::super::named_leases::{NameReadsLag, named_request};
use super::*;
use crate::operations::NatsKvOperationStore;
use crate::quota::NatsKvQuotaStore;
use trogon_sandbox_contract::{CreateQuotaStep, LeaseAccounting};

#[derive(Clone, Copy)]
enum QuotaStepCut {
    Reserved,
    Counted,
    Cleared,
    Dispatch,
}

struct InterruptedQuotaStepStore {
    inner: Arc<dyn OperationStore>,
    operation: OperationId,
    step: QuotaStepCut,
    remaining: AtomicU32,
    entered: tokio::sync::Notify,
}

impl InterruptedQuotaStepStore {
    fn new(operation: &str, step: QuotaStepCut, remaining: u32) -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            inner: Arc::new(InMemoryOperationStore::new()),
            operation: op_id(operation)?,
            step,
            remaining: AtomicU32::new(remaining),
            entered: tokio::sync::Notify::new(),
        }))
    }

    fn interrupts(&self, previous: &OperationRecord, next: &OperationRecord) -> bool {
        if next.id != self.operation {
            return false;
        }
        let Some(OperationRequest::Create {
            quota: before,
            dispatch: sent_before,
            ..
        }) = &previous.request
        else {
            return false;
        };
        let (after, sent_after) = match &next.request {
            Some(OperationRequest::Create { quota, dispatch, .. }) if next.state == OperationState::Running => {
                (quota, dispatch.is_some())
            }
            None if next.state.is_terminal() && matches!(self.step, QuotaStepCut::Cleared) => (&None, false),
            _ => return false,
        };
        match self.step {
            QuotaStepCut::Reserved => before.is_none() && matches!(after, Some(CreateQuotaStep::Reserved { .. })),
            QuotaStepCut::Counted => {
                !matches!(before, Some(CreateQuotaStep::Counted)) && matches!(after, Some(CreateQuotaStep::Counted))
            }
            QuotaStepCut::Cleared => {
                matches!(
                    before,
                    Some(
                        CreateQuotaStep::Reserved { .. }
                            | CreateQuotaStep::Releasing { .. }
                            | CreateQuotaStep::Reconnecting { .. }
                    )
                ) && after.is_none()
            }
            QuotaStepCut::Dispatch => sent_before.is_none() && sent_after,
        }
    }
}

#[async_trait::async_trait]
impl OperationStore for InterruptedQuotaStepStore {
    async fn get(&self, key: &str) -> Result<Option<Entry>, crate::operations::OperationStoreError> {
        self.inner.get(key).await
    }

    async fn create(&self, key: &str, value: Bytes) -> Result<Option<u64>, crate::operations::OperationStoreError> {
        self.inner.create(key, value).await
    }

    async fn update(
        &self,
        key: &str,
        value: Bytes,
        revision: u64,
    ) -> Result<Option<u64>, crate::operations::OperationStoreError> {
        if let Some(previous) = self.inner.get(key).await?
            && let (Ok(before), Ok(after)) = (
                serde_json::from_slice::<OperationRecord>(&previous.value),
                serde_json::from_slice::<OperationRecord>(&value),
            )
            && self.interrupts(&before, &after)
            && self
                .remaining
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
                .is_ok()
        {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        self.inner.update(key, value, revision).await
    }

    async fn delete(&self, key: &str, revision: Option<u64>) -> Result<bool, crate::operations::OperationStoreError> {
        self.inner.delete(key, revision).await
    }

    async fn keys(&self, prefix: &str) -> Result<Vec<String>, crate::operations::OperationStoreError> {
        self.inner.keys(prefix).await
    }
}

struct InterruptedWorkerReply {
    inner: Arc<LaunchBus>,
    interrupt: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
}

impl InterruptedWorkerReply {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: LaunchBus::new(false),
            interrupt: std::sync::atomic::AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
        })
    }
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for InterruptedWorkerReply {
    async fn request(&self, subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        let reply = self.inner.request(subject, payload).await?;
        if self.interrupt.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(reply)
    }

    async fn publish(&self, subject: &str, payload: Bytes) -> anyhow::Result<()> {
        self.inner.publish(subject, payload).await
    }
}

pub(super) async fn interrupt_quota_drive<T: std::fmt::Debug + Send + 'static>(
    barrier: &tokio::sync::Notify,
    drive: impl std::future::Future<Output = T> + Send + 'static,
) -> anyhow::Result<Option<T>> {
    let mut task = tokio::spawn(drive);
    tokio::select! {
        _ = barrier.notified() => {
            task.abort();
            let outcome = task.await;
            assert!(matches!(outcome, Err(ref error) if error.is_cancelled()));
            Ok(None)
        }
        result = &mut task => Ok(Some(result?)),
        _ = tokio::time::sleep(Duration::from_secs(5)) => {
            task.abort();
            let _ = task.await;
            Err(anyhow::anyhow!("public broker drive neither reached the crash barrier nor completed"))
        }
    }
}

fn quota_restarted(
    previous: &BrokerCore,
    bus: Arc<dyn crate::bus::BrokerBus>,
    store: Arc<dyn OperationStore>,
    owner: &str,
) -> anyhow::Result<Arc<BrokerCore>> {
    Ok(Arc::new(restarted(previous, bus, store.clone())?.with_operations(
        Arc::new(crate::operations::Operations::new(store, owner)),
    )))
}

pub(super) async fn durable_quota_values(core: &BrokerCore, tenant: &TenantId) -> anyhow::Result<(u32, u32, u32)> {
    Ok(core
        .quota
        .quota_record(tenant)
        .await?
        .map(|record| {
            (
                record.cpu_seconds_used,
                record.wall_seconds_used,
                record.active_lease_count(),
            )
        })
        .unwrap_or_default())
}

pub(super) async fn reconcile_positive_legacy_receipt(
    core: &BrokerCore,
    bus: &LaunchBus,
    store: &Arc<dyn OperationStore>,
    tenant: &TenantId,
    operation: &str,
) -> TestResult {
    let key = crate::operations::op_key(tenant, &op_id(operation)?);
    let found = store.get(&key).await?.ok_or("record missing")?;
    let mut operation: OperationRecord = serde_json::from_slice(&found.value)?;
    let lease_id = operation.target.clone().ok_or("operation has no target lease")?;
    let Some(OperationRequest::Create {
        request,
        attempt_id,
        quota: Some(CreateQuotaStep::Reserved {
            reservation: Some(reservation),
            ..
        }),
        ..
    }) = &operation.request
    else {
        return Err("positive reconciliation requires the original typed reservation".into());
    };
    assert_eq!(&reservation.attempt_id, attempt_id);
    assert_eq!(reservation.created_at, operation.requested_at);
    let receipt = bus
        .receipts
        .lock()
        .map_err(|_| "poisoned lock")?
        .get(lease_id.as_str())
        .cloned()
        .ok_or("the original worker observed this exact allocation receipt")?;
    assert!(
        bus.launched
            .lock()
            .map_err(|_| "poisoned lock")?
            .contains(lease_id.as_str())
    );
    let mut active = running_source_record(tenant, &lease_id)?;
    active.provider = request.provider_pref[0];
    active.sandbox_id = receipt.sandbox_id.to_string();
    active.worker_id = receipt.worker_id;
    active.spec = request.spec.clone();
    active.name = request.name.clone();
    active.tags = request.tags.clone();
    active.created_at = operation.requested_at;
    active.deadline = operation.requested_at + Duration::from_secs(u64::from(request.ttl_seconds));
    active.cpu_seconds_consumed = reservation.cpu_seconds;
    active.wall_seconds_consumed = reservation.wall_seconds;
    active.quota_reservation = Some(reservation.clone());
    core.active_leases.put(&active).await?;
    operation.next_attempt_at = None;
    assert!(
        store
            .update(&key, serde_json::to_vec(&operation)?.into(), found.revision)
            .await?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn durable_quota_count_survives_two_lost_counted_writes() -> TestResult {
    let operation = "quota-count-crash";
    let fault = InterruptedQuotaStepStore::new(operation, QuotaStepCut::Counted, 2)?;
    let store: Arc<dyn OperationStore> = fault.clone();
    let bus = LaunchBus::new(false);
    let tenant = TenantId::new("test-tenant")?;
    let mut core = Arc::new(durable_core(bus.clone(), store.clone(), "quota/a")?);
    let request_core = core.clone();
    let request = create_with(ProviderKind::Mock, operation)?;
    interrupt_quota_drive(&fault.entered, async move {
        request_core.handle_lease_request(request).await
    })
    .await?;
    let mut observed = vec![durable_quota_values(&core, &tenant).await?];
    for owner in ["quota/b", "quota/c", "quota/d"] {
        core = quota_restarted(&core, bus.clone(), store.clone(), owner)?;
        let recovering = core.clone();
        interrupt_quota_drive(&fault.entered, async move { recovering.recover_operations().await }).await?;
        observed.push(durable_quota_values(&core, &tenant).await?);
    }
    assert_eq!(
        store_record(&store, &tenant, operation).await?.state,
        OperationState::Succeeded
    );
    assert_eq!(bus.launches()?, 1);
    assert_eq!(
        observed,
        vec![(60, 300, 1); 4],
        "one operation holds one budget and active slot through repeated recovery"
    );
    Ok(())
}

#[tokio::test]
async fn durable_quota_reservation_survives_a_lost_initial_step_write() -> TestResult {
    let operation = "quota-reserve-crash";
    let fault = InterruptedQuotaStepStore::new(operation, QuotaStepCut::Reserved, 1)?;
    let store: Arc<dyn OperationStore> = fault.clone();
    let bus = LaunchBus::new(false);
    let tenant = TenantId::new("test-tenant")?;
    let first = Arc::new(durable_core(bus.clone(), store.clone(), "quota/a")?);
    let creating = first.clone();
    let request = create_with(ProviderKind::Mock, operation)?;
    interrupt_quota_drive(
        &fault.entered,
        async move { creating.handle_lease_request(request).await },
    )
    .await?;
    let second = quota_restarted(&first, bus.clone(), store.clone(), "quota/b")?;
    second.recover_operations().await;
    let third = quota_restarted(&second, bus.clone(), store.clone(), "quota/c")?;
    third.recover_operations().await;
    assert_eq!(
        store_record(&store, &tenant, operation).await?.state,
        OperationState::Succeeded
    );
    assert_eq!(bus.launches()?, 1);
    assert_eq!(
        durable_quota_values(&third, &tenant).await?,
        (60, 300, 1),
        "a lost operation step must not reserve the same budget twice"
    );
    Ok(())
}

#[tokio::test]
async fn durable_quota_refund_replay_preserves_an_unrelated_reservation() -> TestResult {
    let operation = "quota-refund-crash";
    let fault = InterruptedQuotaStepStore::new(operation, QuotaStepCut::Cleared, 2)?;
    let store: Arc<dyn OperationStore> = fault.clone();
    let bus = InterruptedWorkerReply::new();
    let tenant = TenantId::new("test-tenant")?;
    let mut core = Arc::new(durable_core(bus.clone(), store.clone(), "quota/a")?);
    let mut anchor = make_request(vec![ProviderKind::Mock])?;
    anchor.idempotency_key = LeaseRequestKey::new("quota-anchor-key")?;
    assert!(matches!(
        core.handle_lease_request(anchor).await,
        LeaseResponse::Granted(_)
    ));
    bus.interrupt.store(true, Ordering::SeqCst);
    let creating = core.clone();
    let request = create_with(ProviderKind::Mock, operation)?;
    interrupt_quota_drive(
        &bus.entered,
        async move { creating.handle_lease_request(request).await },
    )
    .await?;
    let mut observed = vec![durable_quota_values(&core, &tenant).await?];
    reconcile_positive_legacy_receipt(&core, &bus.inner, &store, &tenant, operation).await?;
    for owner in ["quota/b", "quota/c", "quota/d"] {
        core = quota_restarted(&core, bus.clone(), store.clone(), owner)?;
        let recovering = core.clone();
        interrupt_quota_drive(&fault.entered, async move { recovering.recover_operations().await }).await?;
        observed.push(durable_quota_values(&core, &tenant).await?);
    }
    assert_eq!(
        store_record(&store, &tenant, operation).await?.state,
        OperationState::Succeeded
    );
    assert_eq!(bus.inner.launches()?, 2);
    assert_eq!(
        durable_quota_values(&core, &tenant).await?,
        (120, 600, 2),
        "replayed refund must preserve the unrelated lease budget; snapshots: {observed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn durable_quota_refund_recovery_preserves_the_original_provider_denial() -> TestResult {
    let operation = "quota-denial-refund";
    let fault = InterruptedQuotaStepStore::new(operation, QuotaStepCut::Cleared, 2)?;
    let store: Arc<dyn OperationStore> = fault.clone();
    let bus = Arc::new(RefusedRedriveBus {
        dispatches: AtomicU32::new(1),
    });
    let tenant = TenantId::new("test-tenant")?;
    let mut core = Arc::new(durable_core(bus.clone(), store.clone(), "denial/a")?);
    let creating = core.clone();
    let request = create_with(ProviderKind::Mock, operation)?;
    interrupt_quota_drive(
        &fault.entered,
        async move { creating.handle_lease_request(request).await },
    )
    .await?;
    assert_eq!(durable_quota_values(&core, &tenant).await?, (0, 0, 0));
    for owner in ["denial/b", "denial/c", "denial/d"] {
        core = quota_restarted(&core, bus.clone(), store.clone(), owner)?;
        let recovering = core.clone();
        interrupt_quota_drive(&fault.entered, async move { recovering.recover_operations().await }).await?;
        assert_eq!(durable_quota_values(&core, &tenant).await?, (0, 0, 0));
    }
    let done = store_record(&store, &tenant, operation).await?;
    assert!(
        matches!(&done.error,
        Some(LeaseError::ProviderLaunchFailed { provider: ProviderKind::Mock, reason }) if reason == "image unavailable"),
        "refund recovery must retain the definitive provider denial: {:?}",
        done.error
    );
    assert_eq!(done.state, OperationState::Failed);
    assert_eq!(
        bus.dispatches.load(Ordering::SeqCst),
        2,
        "a definitive refusal is not dispatched again"
    );
    assert!(core.active_leases.all().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn durable_quota_preflight_denial_keeps_unsettled_ownership_past_the_retry_limit() -> TestResult {
    let operation = "quota-preflight-crash";
    let store = op_store();
    let bus = InterruptedWorkerReply::new();
    let tenant = TenantId::new("test-tenant")?;
    let mut core = Arc::new(durable_core(bus.clone(), store.clone(), "preflight/a")?);
    bus.interrupt.store(true, Ordering::SeqCst);
    let creating = core.clone();
    let request = create_with(ProviderKind::Mock, operation)?;
    interrupt_quota_drive(
        &bus.entered,
        async move { creating.handle_lease_request(request).await },
    )
    .await?;
    assert_eq!(bus.inner.launches()?, 1);
    assert_eq!(durable_quota_values(&core, &tenant).await?, (60, 300, 1));
    for index in 0..crate::operations::MAX_ATTEMPTS + 2 {
        let key = crate::operations::op_key(&tenant, &op_id(operation)?);
        let found = store.get(&key).await?.ok_or("record missing")?;
        let mut due: OperationRecord = serde_json::from_slice(&found.value)?;
        due.next_attempt_at = None;
        assert!(
            store
                .update(&key, Bytes::from(serde_json::to_vec(&due)?), found.revision)
                .await?
                .is_some()
        );
        core = quota_restarted(&core, bus.clone(), store.clone(), &format!("preflight/{index}"))?;
        Arc::get_mut(&mut core)
            .ok_or("the core is still shared")?
            .config
            .default_max_cpu_per_request = 1;
        core.recover_operations().await;
        let waiting = store_record(&store, &tenant, operation).await?;
        assert!(
            !waiting.state.is_terminal(),
            "unsettled worker and quota authority must survive attempt {index}"
        );
        assert!(
            waiting.request.is_some(),
            "recovery must retain the exact create intent"
        );
        assert_eq!(durable_quota_values(&core, &tenant).await?, (60, 300, 1));
        assert_eq!(
            bus.inner.launches()?,
            1,
            "the stricter admission policy must prevent a new dispatch"
        );
    }
    let key = crate::operations::op_key(&tenant, &op_id(operation)?);
    let found = store.get(&key).await?.ok_or("record missing")?;
    let mut due: OperationRecord = serde_json::from_slice(&found.value)?;
    due.next_attempt_at = None;
    assert!(
        store
            .update(&key, Bytes::from(serde_json::to_vec(&due)?), found.revision)
            .await?
            .is_some()
    );
    core = quota_restarted(&core, bus.clone(), store.clone(), "preflight/restored")?;
    reconcile_positive_legacy_receipt(&core, &bus.inner, &store, &tenant, operation).await?;
    core.recover_operations().await;
    let done = store_record(&store, &tenant, operation).await?;
    assert_eq!(done.state, OperationState::Succeeded);
    assert_eq!(
        bus.inner.launches()?,
        1,
        "positive reconciliation preserves the original allocation"
    );
    assert_eq!(bus.inner.calls.load(Ordering::SeqCst), 1);
    assert_eq!(durable_quota_values(&core, &tenant).await?, (60, 300, 1));
    Ok(())
}

#[tokio::test]
async fn durable_quota_nats_replay_and_release_preserve_the_exact_receipt() -> TestResult {
    let server = crate::test_support::LocalNats::start().await;
    let js = async_nats::jetstream::new(server.client.clone());
    for prewarm in [false, true] {
        let operation = if prewarm { "nats-prewarm" } else { "nats-tenant" };
        let bucket = format!("quota-{operation}");
        let durable = Arc::new(NatsKvOperationStore::new(js.clone(), operation, 1).await?);
        let fault = Arc::new(InterruptedQuotaStepStore {
            inner: durable,
            operation: op_id(operation)?,
            step: QuotaStepCut::Counted,
            remaining: AtomicU32::new(2),
            entered: tokio::sync::Notify::new(),
        });
        let store: Arc<dyn OperationStore> = fault.clone();
        let bus = LaunchBus::new(false);
        let tenant = TenantId::new("test-tenant")?;
        let mut first = durable_core(bus.clone(), store.clone(), "nats/a")?;
        first.quota = Arc::new(NatsKvQuotaStore::new(js.clone(), &bucket).await?);
        let mut core = Arc::new(first);
        let mut request = create_with(ProviderKind::Mock, operation)?;
        request.prewarm = LeasePrewarm::from(prewarm);
        let creating = core.clone();
        interrupt_quota_drive(
            &fault.entered,
            async move { creating.handle_lease_request(request).await },
        )
        .await?;
        for owner in ["nats/b", "nats/c", "nats/d"] {
            core = quota_restarted(&core, bus.clone(), store.clone(), owner)?;
            Arc::get_mut(&mut core).ok_or("the core is still shared")?.quota =
                Arc::new(NatsKvQuotaStore::new(js.clone(), &bucket).await?);
            let recovering = core.clone();
            interrupt_quota_drive(&fault.entered, async move { recovering.recover_operations().await }).await?;
            let quota = core.quota.quota_record(&tenant).await?.ok_or("record missing")?;
            assert_eq!(
                (
                    quota.cpu_seconds_used,
                    quota.wall_seconds_used,
                    quota.active_lease_count()
                ),
                if prewarm { (0, 0, 0) } else { (60, 300, 1) }
            );
            assert_eq!(
                (quota.prewarm.active_count, quota.prewarm.total_cpu_seconds),
                if prewarm { (1, 60) } else { (0, 0) }
            );
        }
        let done = store_record(&store, &tenant, operation).await?;
        assert_eq!(done.state, OperationState::Succeeded);
        let Some(OperationResult::Granted(grant)) = done.result else {
            return Err("create is granted".into());
        };
        let mut lease = core.active_leases.get(&grant.lease_id).await?.ok_or("record missing")?;
        let receipt = lease
            .quota_reservation
            .clone()
            .ok_or("durable release retains quota authority")?;
        assert_eq!(receipt.created_at, done.requested_at);
        assert_eq!(
            receipt.accounting,
            if prewarm {
                LeaseAccounting::Prewarm
            } else {
                LeaseAccounting::Tenant
            }
        );
        assert!(
            lease.dispatch_attempt.is_none(),
            "legacy creates have no fabricated dispatch target"
        );
        lease.created_at += Duration::from_secs(86400);
        core.active_leases.put(&lease).await?;
        core.handle_cancel(grant.lease_id, LeaseReleasedReason::Cancelled)
            .await?;
        assert!(!core.quota.release_attempt(&receipt, &core.quota_limits()).await?);
        let quota = core.quota.quota_record(&tenant).await?.ok_or("record missing")?;
        assert_eq!(
            (
                quota.cpu_seconds_used,
                quota.wall_seconds_used,
                quota.active_lease_count()
            ),
            (0, 0, 0)
        );
        assert_eq!((quota.prewarm.active_count, quota.prewarm.total_cpu_seconds), (0, 0));
        assert_eq!(bus.launches()?, 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_create_that_reconnected_a_named_holder_settles_after_a_crash_before_its_receipt() -> TestResult {
    let operation = "reconnect-crash";
    let fault = InterruptedQuotaStepStore::new(operation, QuotaStepCut::Cleared, 1)?;
    let store: Arc<dyn OperationStore> = fault.clone();
    let bus = LaunchBus::new(false);
    let mut first = durable_core(bus.clone(), store.clone(), "reconnect/a")?;
    first.named_leases = Arc::new(NameReadsLag(Default::default()));
    let mut core = Arc::new(first);
    let mut holder_request = named_request("holder-key")?;
    holder_request.operation_id = Some(op_id("holder-create")?);
    let LeaseResponse::Granted(holder) = core.handle_lease_request(holder_request).await else {
        return Err("fixture denied".into());
    };
    let mut request = named_request("other-key")?;
    let tenant = request.tenant.clone();
    let before = durable_quota_values(&core, &tenant).await?;
    request.operation_id = Some(op_id(operation)?);
    let creating = core.clone();
    let crashed = interrupt_quota_drive(
        &fault.entered,
        async move { creating.handle_lease_request(request).await },
    )
    .await?;
    assert!(
        crashed.is_none(),
        "the create must stop before its receipt settles: {crashed:?}"
    );

    let key = crate::operations::op_key(&tenant, &op_id(operation)?);
    for owner in ["reconnect/b", "reconnect/c", "reconnect/d"] {
        let found = store.get(&key).await?.ok_or("record missing")?;
        let mut due: OperationRecord = serde_json::from_slice(&found.value)?;
        if due.state.is_terminal() {
            break;
        }
        due.next_attempt_at = None;
        store
            .update(&key, Bytes::from(serde_json::to_vec(&due)?), found.revision)
            .await?
            .ok_or("the record changed under the test")?;
        core = quota_restarted(&core, bus.clone(), store.clone(), owner)?;
        core.recover_operations().await;
    }
    let done = store_record(&store, &tenant, operation).await?;
    assert_eq!(done.state, OperationState::Succeeded, "{:?}", done.error);
    assert!(
        matches!(&done.result, Some(OperationResult::Granted(grant)) if grant.lease_id == holder.lease_id),
        "the redrive answers with the reconnected holder: {:?}",
        done.result
    );
    assert_eq!(
        durable_quota_values(&core, &tenant).await?,
        before,
        "the reservation went back once"
    );
    assert_eq!(bus.launches()?, 1);
    Ok(())
}

/// Stops the first drive after it stored its reservation but before it stored
/// the dispatch intent, so no worker saw the create.
async fn reserved_but_unsent(
    operation: &str,
    provider: ProviderKind,
) -> anyhow::Result<(Arc<BrokerCore>, Arc<LaunchBus>, Arc<dyn OperationStore>, TenantId)> {
    let (first, bus, store, tenant, _) = reserved_but_unsent_cut(operation, provider, 1).await?;
    Ok((first, bus, store, tenant))
}

/// [`reserved_but_unsent`], with `cuts - 1` more drives stopped at their own
/// dispatch-intent write.
async fn reserved_but_unsent_cut(
    operation: &str,
    provider: ProviderKind,
    cuts: u32,
) -> anyhow::Result<(
    Arc<BrokerCore>,
    Arc<LaunchBus>,
    Arc<dyn OperationStore>,
    TenantId,
    Arc<InterruptedQuotaStepStore>,
)> {
    let fault = InterruptedQuotaStepStore::new(operation, QuotaStepCut::Dispatch, cuts)?;
    let store: Arc<dyn OperationStore> = fault.clone();
    let bus = LaunchBus::new(false);
    let tenant = TenantId::new("test-tenant")?;
    let first = Arc::new(durable_core(bus.clone(), store.clone(), "unsent/a")?);
    let creating = first.clone();
    let request = create_with(provider, operation)?;
    interrupt_quota_drive(
        &fault.entered,
        async move { creating.handle_lease_request(request).await },
    )
    .await?;
    let Some(OperationRequest::Create { dispatch, quota, .. }) =
        store_record(&store, &tenant, operation).await?.request
    else {
        anyhow::bail!("the create intent is gone");
    };
    assert!(dispatch.is_none(), "the cut lands before the dispatch intent");
    assert!(matches!(quota, Some(CreateQuotaStep::Reserved { .. })));
    assert_eq!(durable_quota_values(&first, &tenant).await?, (60, 300, 1));
    assert_eq!(bus.launches()?, 0);
    Ok((first, bus, store, tenant, fault))
}

#[tokio::test]
async fn durable_quota_redrive_denied_before_dispatch_releases_its_reservation() -> TestResult {
    let operation = "quota-unsent-denied";
    let (first, bus, store, tenant) = reserved_but_unsent(operation, ProviderKind::Mock).await?;
    let mut core = quota_restarted(&first, bus.clone(), store.clone(), "unsent/b")?;
    Arc::get_mut(&mut core)
        .ok_or("the core is still shared")?
        .config
        .default_max_cpu_per_request = 1;
    core.recover_operations().await;
    assert_eq!(
        store_record(&store, &tenant, operation).await?.state,
        OperationState::Failed
    );
    assert_eq!(bus.launches()?, 0);
    assert_eq!(
        durable_quota_values(&core, &tenant).await?,
        (0, 0, 0),
        "a denied create that never dispatched must give its reservation back"
    );
    Ok(())
}

#[tokio::test]
async fn durable_quota_redrive_after_an_unsent_dispatch_launches_once() -> TestResult {
    let operation = "quota-unsent-redrive";
    let (first, bus, store, tenant) = reserved_but_unsent(operation, ProviderKind::Mock).await?;
    let core = quota_restarted(&first, bus.clone(), store.clone(), "unsent/b")?;
    core.recover_operations().await;
    assert_eq!(
        store_record(&store, &tenant, operation).await?.state,
        OperationState::Succeeded
    );
    assert_eq!(bus.launches()?, 1);
    assert_eq!(durable_quota_values(&core, &tenant).await?, (60, 300, 1));
    Ok(())
}

/// The receipt the first drive saved for its legacy pick.
async fn saved_receipt(
    store: &Arc<dyn OperationStore>,
    tenant: &TenantId,
    operation: &str,
) -> anyhow::Result<trogon_sandbox_contract::AttemptQuotaReservation> {
    match store_record(store, tenant, operation).await?.request {
        Some(OperationRequest::Create {
            quota:
                Some(CreateQuotaStep::Reserved {
                    reservation: Some(reservation),
                    ..
                }),
            ..
        }) => Ok(reservation),
        _ => anyhow::bail!("the saved reservation is gone"),
    }
}

/// A restarted core whose registry offers a targeted E2B worker.
async fn targeted_restart(
    first: &BrokerCore,
    bus: Arc<dyn crate::bus::BrokerBus>,
    store: Arc<dyn OperationStore>,
    owner: &str,
) -> anyhow::Result<Arc<BrokerCore>> {
    let mut core = quota_restarted(first, bus, store, owner)?;
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let mut heartbeat = worker_heartbeat("e2b-targeted", ProviderKind::E2b, default_capability_profile())?;
    heartbeat.dispatch_protocol = trogon_sandbox_contract::WorkerDispatchProtocol::TargetedV1;
    heartbeat.supports_lease_epoch = trogon_sandbox_contract::CapabilitySupport::Supported;
    registry.inject(heartbeat).await;
    Arc::get_mut(&mut core)
        .ok_or_else(|| anyhow::anyhow!("the core is still shared"))?
        .worker_registry = registry;
    Ok(core)
}

/// Checks that the granted lease's attempt holds the very receipt the first
/// drive saved, and that it is the only charge: releasing it empties quota.
async fn assert_one_reused_receipt(
    core: &BrokerCore,
    store: &Arc<dyn OperationStore>,
    tenant: &TenantId,
    operation: &str,
    saved: &trogon_sandbox_contract::AttemptQuotaReservation,
) -> TestResult {
    let done = store_record(store, tenant, operation).await?;
    assert_eq!(done.state, OperationState::Succeeded);
    let Some(OperationResult::Granted(grant)) = done.result else {
        return Err("create is granted".into());
    };
    let lease = core.active_leases.get(&grant.lease_id).await?.ok_or("record missing")?;
    assert!(
        lease.dispatch_attempt.is_some(),
        "the redrive went to the targeted worker"
    );
    assert_eq!(&BrokerCore::attempt_reservation(&lease)?, saved);
    assert_eq!(durable_quota_values(core, tenant).await?, (60, 300, 1));
    assert!(core.quota.release_attempt(saved, &core.quota_limits()).await?);
    assert_eq!(
        durable_quota_values(core, tenant).await?,
        (0, 0, 0),
        "the saved receipt is the create's only charge"
    );
    Ok(())
}

#[tokio::test]
async fn durable_quota_redrive_onto_a_targeted_worker_reuses_the_legacy_reservation() -> TestResult {
    let operation = "quota-unsent-targeted";
    let (first, bus, store, tenant) = reserved_but_unsent(operation, ProviderKind::E2b).await?;
    let saved = saved_receipt(&store, &tenant, operation).await?;
    let core = targeted_restart(&first, bus.clone(), store.clone(), "unsent/b").await?;
    core.recover_operations().await;
    assert_eq!(bus.launches()?, 1);
    assert_eq!(
        bus.calls.load(Ordering::SeqCst),
        1,
        "the targeted worker launched it once"
    );
    assert_one_reused_receipt(&core, &store, &tenant, operation, &saved).await
}

#[tokio::test]
async fn durable_quota_targeted_redrive_that_crashed_before_its_dispatch_reuses_the_reservation() -> TestResult {
    let operation = "quota-unsent-targeted-crash";
    let (first, bus, store, tenant, fault) = reserved_but_unsent_cut(operation, ProviderKind::E2b, 2).await?;
    let saved = saved_receipt(&store, &tenant, operation).await?;
    // The second drive journals its targeted attempt on the saved receipt,
    // then stops before it stores the dispatch intent.
    let second = targeted_restart(&first, bus.clone(), store.clone(), "unsent/b").await?;
    let driving = second.clone();
    interrupt_quota_drive(&fault.entered, async move { driving.recover_operations().await }).await?;
    assert_eq!(bus.calls.load(Ordering::SeqCst), 0, "no worker saw the attempt");
    assert_eq!(durable_quota_values(&second, &tenant).await?, (60, 300, 1));
    let third = targeted_restart(&second, bus.clone(), store.clone(), "unsent/c").await?;
    third.recover_operations().await;
    assert_eq!(bus.launches()?, 1);
    assert_one_reused_receipt(&third, &store, &tenant, operation, &saved).await
}

/// A targeted worker that refuses every launch and confirms every teardown.
struct RefusingTargetedBus {
    dispatches: AtomicU32,
}

#[async_trait::async_trait]
impl crate::bus::BrokerBus for RefusingTargetedBus {
    async fn request(&self, _subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        if let Ok(cleanup) = serde_json::from_slice::<trogon_sandbox_contract::ProviderCleanupRequest>(&payload) {
            let response = trogon_sandbox_contract::ProviderCleanupResponse::Cleaned {
                identity: cleanup.identity,
                intent: cleanup.intent,
            };
            return Ok(serde_json::to_vec(&response)?.into());
        }
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::to_vec(&ProviderDispatchReply::LaunchFailed {
            provider_error: "image unavailable".into(),
        })?
        .into())
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn durable_quota_targeted_refusal_of_a_reused_reservation_fails_and_releases_it() -> TestResult {
    let operation = "quota-unsent-targeted-refused";
    let (first, _, store, tenant) = reserved_but_unsent(operation, ProviderKind::E2b).await?;
    let refusing = Arc::new(RefusingTargetedBus {
        dispatches: AtomicU32::new(0),
    });
    let core = targeted_restart(&first, refusing.clone(), store.clone(), "unsent/b").await?;
    core.recover_operations().await;
    let done = store_record(&store, &tenant, operation).await?;
    assert_eq!(done.state, OperationState::Failed);
    assert!(
        matches!(&done.error,
        Some(LeaseError::ProviderLaunchFailed { reason, .. }) if reason == "image unavailable"),
        "the create keeps the worker's refusal: {:?}",
        done.error
    );
    assert_eq!(refusing.dispatches.load(Ordering::SeqCst), 1);
    assert_eq!(durable_quota_values(&core, &tenant).await?, (0, 0, 0));
    Ok(())
}

/// A targeted attempt on the saved receipt that a broker which lost its
/// claim while preparing it tore down, leaving the receipt to the operation.
async fn stale_broker_teardown(
    operation: &str,
) -> anyhow::Result<(Arc<BrokerCore>, Arc<LaunchBus>, Arc<dyn OperationStore>, TenantId)> {
    let (first, bus, store, tenant, fault) = reserved_but_unsent_cut(operation, ProviderKind::E2b, 2).await?;
    let second = targeted_restart(&first, bus.clone(), store.clone(), "unsent/b").await?;
    let driving = second.clone();
    interrupt_quota_drive(&fault.entered, async move { driving.recover_operations().await }).await?;
    let Some(OperationRequest::Create { request, .. }) = store_record(&store, &tenant, operation).await?.request else {
        anyhow::bail!("the create intent is gone");
    };
    let journal = second
        .idempotency
        .get_attempt(&tenant, &request.idempotency_key)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the attempt is journaled"))?;
    second.discard_unstarted(&journal, true).await?;
    assert_eq!(durable_quota_values(&second, &tenant).await?, (60, 300, 1));
    Ok((second, bus, store, tenant))
}

#[tokio::test]
async fn durable_quota_reused_reservation_left_by_a_stale_broker_is_released_on_redrive() -> TestResult {
    let operation = "quota-unsent-targeted-stale";
    let (second, bus, store, tenant) = stale_broker_teardown(operation).await?;
    let third = targeted_restart(&second, bus.clone(), store.clone(), "unsent/c").await?;
    third.recover_operations().await;
    let done = store_record(&store, &tenant, operation).await?;
    assert!(
        done.progress
            .as_deref()
            .is_some_and(|progress| progress.contains("ended before it launched")),
        "the redrive reports the ended attempt: {:?}",
        done.progress
    );
    assert_eq!(bus.calls.load(Ordering::SeqCst), 0);
    assert_eq!(durable_quota_values(&third, &tenant).await?, (0, 0, 0));
    Ok(())
}

#[tokio::test]
async fn durable_quota_cancel_after_a_stale_broker_teardown_releases_the_reused_reservation() -> TestResult {
    let operation = "quota-unsent-targeted-stale-cancel";
    let (second, bus, store, tenant) = stale_broker_teardown(operation).await?;
    let third = targeted_restart(&second, bus.clone(), store.clone(), "unsent/c").await?;
    third
        .operations
        .as_ref()
        .ok_or("durable operations are on")?
        .request_cancel(&tenant, &op_id(operation)?, SystemTime::now())
        .await?;
    third.recover_operations().await;
    let done = store_record(&store, &tenant, operation).await?;
    assert!(done.state.is_terminal(), "the cancel settles: {:?}", done.state);
    assert_eq!(bus.calls.load(Ordering::SeqCst), 0);
    assert_eq!(durable_quota_values(&third, &tenant).await?, (0, 0, 0));
    Ok(())
}

#[tokio::test]
async fn durable_quota_cancel_after_a_stale_broker_teardown_releases_a_releasing_step() -> TestResult {
    let operation = "quota-unsent-targeted-stale-cancel-releasing";
    let (second, bus, store, tenant) = stale_broker_teardown(operation).await?;
    let reservation = saved_receipt(&store, &tenant, operation).await?;
    let key = crate::operations::op_key(&tenant, &op_id(operation)?);
    let entry = store.get(&key).await?.ok_or("the operation is stored")?;
    let mut record: OperationRecord = serde_json::from_slice(&entry.value)?;
    let Some(OperationRequest::Create { quota, .. }) = record.request.as_mut() else {
        return Err("the create intent is gone".into());
    };
    *quota = Some(CreateQuotaStep::Releasing {
        reservation,
        error: LeaseError::ProviderLaunchFailed {
            provider: ProviderKind::E2b,
            reason: "image unavailable".to_owned(),
        },
    });
    store
        .update(&key, serde_json::to_vec(&record)?.into(), entry.revision)
        .await?;
    let third = targeted_restart(&second, bus.clone(), store.clone(), "unsent/c").await?;
    third
        .operations
        .as_ref()
        .ok_or("durable operations are on")?
        .request_cancel(&tenant, &op_id(operation)?, SystemTime::now())
        .await?;
    third.recover_operations().await;
    let done = store_record(&store, &tenant, operation).await?;
    assert!(done.state.is_terminal(), "the cancel settles: {:?}", done.state);
    assert_eq!(bus.calls.load(Ordering::SeqCst), 0);
    assert_eq!(durable_quota_values(&third, &tenant).await?, (0, 0, 0));
    Ok(())
}
