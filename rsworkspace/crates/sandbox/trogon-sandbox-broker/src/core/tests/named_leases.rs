use super::*;
use crate::active_lease::{ActiveLeaseStore, ActiveLeaseStoreError};
use std::time::SystemTime;

#[tokio::test]
async fn racing_named_creates_provision_one_lease() -> TestResult {
    let core = Arc::new(make_core(mock_provider_response()?)?);
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);

    let mut creators = Vec::new();
    for n in 0..6 {
        let core = core.clone();
        let mut request = request.clone();
        request.idempotency_key = LeaseRequestKey::new(format!("race-{n}"))?;
        creators.push(tokio::spawn(async move { core.handle_lease_request(request).await }));
    }
    let mut granted = Vec::new();
    for creator in creators {
        match creator.await? {
            LeaseResponse::Granted(g) => granted.push(g.lease_id),
            LeaseResponse::Denied(LeaseError::NameConflict { name }) => {
                assert_eq!(name.as_str(), "workspace");
            }
            other => return Err(format!("unexpected {other:?}").into()),
        }
    }
    let first = granted.first().ok_or("no create was granted")?;
    assert!(granted.iter().all(|id| id == first), "{granted:?}");
    assert_eq!(core.active_leases.all().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_retry_with_the_same_key_reuses_its_own_pending_name_claim() -> TestResult {
    let core = make_core(mock_provider_response()?)?;
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    request.idempotency_key = LeaseRequestKey::new("retry-key")?;
    // A previous attempt claimed the name under the derived id, then died
    // before recording a lease.
    let derived = derived_named_lease_id(&request.tenant, "workspace", "retry-key");
    core.named_leases
        .claim(
            &request.tenant,
            "workspace",
            &derived,
            core.config.provider_dispatch_timeout,
        )
        .await?;
    match core.handle_lease_request(request.clone()).await {
        LeaseResponse::Granted(g) => assert_eq!(g.lease_id, derived),
        other => return Err(format!("unexpected {other:?}").into()),
    }
    // Confirmed after the lease was recorded, so a different key no longer
    // sees a pending claim.
    let held = core
        .named_leases
        .claim(
            &request.tenant,
            "workspace",
            &LeaseId::new("other"),
            core.config.provider_dispatch_timeout,
        )
        .await?;
    assert!(matches!(held, NameClaim::Held { pending: false, .. }), "{held:?}");
    Ok(())
}

#[tokio::test]
async fn a_retry_after_a_recorded_lease_returns_it_without_provisioning_again() -> TestResult {
    let core = make_core(mock_provider_response()?)?;
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    request.idempotency_key = LeaseRequestKey::new("same-key")?;
    let LeaseResponse::Granted(first) = core.handle_lease_request(request.clone()).await else {
        return Err("first create must be granted".into());
    };
    // Drop the cached idempotent grant so the retry reaches the name claim.
    let derived = derived_named_lease_id(&request.tenant, "workspace", "same-key");
    assert_eq!(first.lease_id, derived);
    core.named_leases.clear(&request.tenant, "workspace").await?;
    match core.handle_lease_request(request).await {
        LeaseResponse::Granted(g) => assert_eq!(g.lease_id, first.lease_id),
        other => return Err(format!("unexpected {other:?}").into()),
    }
    assert_eq!(core.active_leases.all().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn another_keys_pending_claim_conflicts_until_it_expires() -> TestResult {
    let core = make_core(mock_provider_response()?)?;
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    let ghost = LeaseId::new("ghost");
    core.named_leases
        .claim(
            &request.tenant,
            "workspace",
            &ghost,
            core.config.provider_dispatch_timeout,
        )
        .await?;
    let response = core.handle_lease_request(request.clone()).await;
    assert!(
        matches!(response, LeaseResponse::Denied(LeaseError::NameConflict { .. })),
        "{response:?}"
    );
    // An expired pending marker no longer blocks the name.
    core.named_leases.clear(&request.tenant, "workspace").await?;
    core.named_leases
        .claim(&request.tenant, "workspace", &ghost, Duration::from_millis(1))
        .await?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    request.idempotency_key = LeaseRequestKey::new("another-key")?;
    let response = core.handle_lease_request(request).await;
    assert!(matches!(response, LeaseResponse::Granted(_)), "{response:?}");
    Ok(())
}

#[tokio::test]
async fn a_failed_grant_releases_the_claimed_name() -> TestResult {
    let core = make_core(Bytes::from_static(b"not a provider response"))?;
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    let tenant = request.tenant.clone();
    let response = core.handle_lease_request(request).await;
    assert!(matches!(response, LeaseResponse::Denied(_)), "{response:?}");
    assert!(core.named_leases.get(&tenant, "workspace").await?.is_none());
    Ok(())
}

#[tokio::test]
async fn delayed_named_delete_cannot_remove_a_newer_lease_mapping() -> TestResult {
    let mut core = make_core(mock_provider_response()?)?;
    let store = Arc::new(GatedNamedClear {
        inner: Default::default(),
        gate_once: true.into(),
        entered: Default::default(),
        resume: Default::default(),
    });
    core.named_leases = store.clone();
    let core = Arc::new(core);
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    let tenant = request.tenant.clone();
    let LeaseResponse::Granted(old) = core.handle_lease_request(request).await else {
        return Err("fixture denied".into());
    };
    let deleting = tokio::spawn({
        let core = core.clone();
        let tenant = tenant.clone();
        async move {
            core.handle_delete_lease(DeleteLeaseRequest {
                tenant,
                lease_id: old.lease_id,
                operation_id: None,
            })
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), store.entered.notified()).await?;
    let newer = LeaseId::new("newer-named-lease");
    store.inner.set(&tenant, "workspace", &newer).await?;
    store.resume.notify_one();
    let response = tokio::time::timeout(Duration::from_secs(2), deleting).await??;
    assert!(matches!(response, DeleteLeaseResponse::Deleted { .. }), "{response:?}");
    assert_eq!(store.inner.get(&tenant, "workspace").await?, Some(newer));
    Ok(())
}

#[tokio::test]
async fn reconciliation_uses_the_journal_deadline_when_a_replica_writes_a_stale_index() -> TestResult {
    let mut core = make_core(mock_provider_response()?)?;
    let bus = Arc::new(CapturingBus::new(mock_provider_response()?));
    core.bus = bus.clone();
    let LeaseResponse::Granted(granted) = core.handle_lease_request(make_request(vec![ProviderKind::Fly])?).await
    else {
        return Err("fixture denied".into());
    };
    let mut stale = core
        .active_leases
        .get(&granted.lease_id)
        .await?
        .ok_or("the granted lease is missing")?;
    stale.deadline = SystemTime::UNIX_EPOCH;
    core.active_leases.put(&stale).await?;
    core.reconcile_expired_leases().await;
    let current = core
        .active_leases
        .get(&granted.lease_id)
        .await?
        .ok_or("the granted lease is missing")?;
    assert_eq!(
        current.status,
        LeaseStatus::Running,
        "a stale index cannot expire an unexpired durable lease"
    );
    assert_eq!(current.deadline, granted.deadline);
    Ok(())
}

/// Grants a named lease under one key, moves its record to `status`, and asks
/// for the same name under another key.
async fn ask_for_a_name_whose_holder_is(
    status: LeaseStatus,
) -> Result<(BrokerCore, LeaseId, LeaseResponse), Box<dyn Error>> {
    let core = make_core(mock_provider_response()?)?;
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    request.idempotency_key = LeaseRequestKey::new("holder-key")?;
    let LeaseResponse::Granted(holder) = core.handle_lease_request(request.clone()).await else {
        return Err("fixture denied".into());
    };
    let mut record = core
        .active_leases
        .get(&holder.lease_id)
        .await?
        .ok_or("the granted lease is missing")?;
    record.status = status;
    core.active_leases.put(&record).await?;
    request.idempotency_key = LeaseRequestKey::new("other-key")?;
    let response = core.handle_lease_request(request).await;
    Ok((core, holder.lease_id, response))
}

#[tokio::test]
async fn a_name_whose_holder_is_still_provisioning_conflicts() -> TestResult {
    let (core, holder, response) = ask_for_a_name_whose_holder_is(LeaseStatus::Pending).await?;
    assert!(
        matches!(response, LeaseResponse::Denied(LeaseError::NameConflict { .. })),
        "{response:?}"
    );
    let tenant = make_request(vec![ProviderKind::Mock])?.tenant;
    assert_eq!(core.named_leases.get(&tenant, "workspace").await?, Some(holder));
    assert_eq!(core.active_leases.all().await?.len(), 1);
    Ok(())
}

/// A paused or dormant lease answers like any verb on it: not running, or
/// waking for a lease being woken.
fn says_holder_is_not_running(response: &LeaseResponse, holder: &LeaseId) -> bool {
    matches!(
        response,
        LeaseResponse::Denied(
            LeaseError::LeaseNotRunning { lease_id } | LeaseError::LeaseWaking { lease_id, .. }
        ) if lease_id == holder
    )
}

#[tokio::test]
async fn a_name_whose_holder_is_paused_or_dormant_keeps_the_holder() -> TestResult {
    for status in [
        LeaseStatus::Paused,
        LeaseStatus::Suspending,
        LeaseStatus::Suspended,
        LeaseStatus::Waking,
    ] {
        let (core, holder, response) = ask_for_a_name_whose_holder_is(status).await?;
        assert!(
            says_holder_is_not_running(&response, &holder),
            "{status:?}: {response:?}"
        );
        let tenant = make_request(vec![ProviderKind::Mock])?.tenant;
        assert_eq!(
            core.named_leases.get(&tenant, "workspace").await?,
            Some(holder.clone()),
            "{status:?}"
        );
        assert_eq!(core.active_leases.all().await?.len(), 1, "{status:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_dormant_holder_answers_before_snapshot_persistence_is_checked() -> TestResult {
    let (core, holder, _) = ask_for_a_name_whose_holder_is(LeaseStatus::Suspended).await?;
    // Automatic persistence refuses this provider mix, but a request for a
    // dormant holder's name creates nothing to persist.
    let mut request = make_request(vec![ProviderKind::Firecracker, ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.idempotency_key = LeaseRequestKey::new("third-key")?;
    let response = core.handle_lease_request(request).await;
    assert!(says_holder_is_not_running(&response, &holder), "{response:?}");
    Ok(())
}

#[tokio::test]
async fn a_name_whose_holder_is_ending_or_ended_is_taken_over() -> TestResult {
    for status in [LeaseStatus::Cancelling, LeaseStatus::Released, LeaseStatus::Failed] {
        let (core, holder, response) = ask_for_a_name_whose_holder_is(status).await?;
        let LeaseResponse::Granted(g) = response else {
            return Err(format!("{status:?}: unexpected {response:?}").into());
        };
        assert_ne!(g.lease_id, holder, "{status:?}");
        let tenant = make_request(vec![ProviderKind::Mock])?.tenant;
        assert_eq!(
            core.named_leases.get(&tenant, "workspace").await?,
            Some(g.lease_id),
            "{status:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_retry_with_a_cached_grant_replays_it_while_the_lease_is_paused() -> TestResult {
    let core = make_core(mock_provider_response()?)?;
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    request.idempotency_key = LeaseRequestKey::new("same-key")?;
    let LeaseResponse::Granted(first) = core.handle_lease_request(request.clone()).await else {
        return Err("first create must be granted".into());
    };
    let mut record = core
        .active_leases
        .get(&first.lease_id)
        .await?
        .ok_or("the granted lease is missing")?;
    record.status = LeaseStatus::Paused;
    core.active_leases.put(&record).await?;
    let response = core.handle_lease_request(request).await;
    let LeaseResponse::Granted(replayed) = response else {
        return Err(format!("the cached grant must be replayed: {response:?}").into());
    };
    assert_eq!(replayed.lease_id, first.lease_id);
    assert_eq!(core.active_leases.all().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_retry_whose_own_lease_is_paused_or_dormant_does_not_provision_over_it() -> TestResult {
    for status in [
        LeaseStatus::Paused,
        LeaseStatus::Suspending,
        LeaseStatus::Suspended,
        LeaseStatus::Waking,
    ] {
        let mut core = make_core(mock_provider_response()?)?;
        let mut request = make_request(vec![ProviderKind::Mock])?;
        request.name = Some(LeaseName::new("workspace")?);
        request.persistent = LeasePersistence::from(false);
        request.idempotency_key = LeaseRequestKey::new("same-key")?;
        let LeaseResponse::Granted(first) = core.handle_lease_request(request.clone()).await else {
            return Err("first create must be granted".into());
        };
        let mut record = core
            .active_leases
            .get(&first.lease_id)
            .await?
            .ok_or("the granted lease is missing")?;
        record.status = status;
        core.active_leases.put(&record).await?;
        // The cached grant expired and the mapping is gone, so the retry
        // wins the claim under its own id and finds its lease's record.
        core.idempotency = Arc::new(InMemoryIdempotencyStore::new());
        core.named_leases.clear(&request.tenant, "workspace").await?;
        let response = core.handle_lease_request(request).await;
        assert!(
            says_holder_is_not_running(&response, &first.lease_id),
            "{status:?}: {response:?}"
        );
        let record = core
            .active_leases
            .get(&first.lease_id)
            .await?
            .ok_or("the lease is missing")?;
        assert_eq!(
            record.status, status,
            "{status:?}: the retry must not provision over it"
        );
    }
    Ok(())
}

/// A name store whose reads have not caught up with its claims, so preflight
/// never sees a holder and every named request reaches `claim_lease_name`: what
/// a request sees when the holder starts running between the two.
pub(super) struct NameReadsLag(pub(super) crate::named_lease::InMemoryNamedLeaseStore);

#[async_trait::async_trait]
impl NamedLeaseStore for NameReadsLag {
    async fn set(
        &self,
        tenant: &TenantId,
        name: &str,
        lease: &LeaseId,
    ) -> Result<(), crate::named_lease::NamedLeaseStoreError> {
        self.0.set(tenant, name, lease).await
    }
    async fn get(&self, _: &TenantId, _: &str) -> Result<Option<LeaseId>, crate::named_lease::NamedLeaseStoreError> {
        Ok(None)
    }
    async fn claim(
        &self,
        tenant: &TenantId,
        name: &str,
        lease: &LeaseId,
        pending_ttl: Duration,
    ) -> Result<NameClaim, crate::named_lease::NamedLeaseStoreError> {
        self.0.claim(tenant, name, lease, pending_ttl).await
    }
    async fn replace_if_matches(
        &self,
        tenant: &TenantId,
        name: &str,
        old: &LeaseId,
        new: &LeaseId,
        pending_ttl: Duration,
    ) -> Result<bool, crate::named_lease::NamedLeaseStoreError> {
        self.0.replace_if_matches(tenant, name, old, new, pending_ttl).await
    }
    async fn confirm(
        &self,
        tenant: &TenantId,
        name: &str,
        lease: &LeaseId,
    ) -> Result<bool, crate::named_lease::NamedLeaseStoreError> {
        self.0.confirm(tenant, name, lease).await
    }
    async fn clear(&self, tenant: &TenantId, name: &str) -> Result<(), crate::named_lease::NamedLeaseStoreError> {
        self.0.clear(tenant, name).await
    }
    async fn clear_if_matches(
        &self,
        tenant: &TenantId,
        name: &str,
        lease: &LeaseId,
    ) -> Result<bool, crate::named_lease::NamedLeaseStoreError> {
        self.0.clear_if_matches(tenant, name, lease).await
    }
}

pub(super) fn named_request(key: &str) -> anyhow::Result<LeaseRequest> {
    let mut request = make_request(vec![ProviderKind::Mock])?;
    request.name = Some(LeaseName::new("workspace")?);
    request.persistent = LeasePersistence::from(false);
    request.idempotency_key = LeaseRequestKey::new(key)?;
    Ok(request)
}

#[tokio::test]
async fn a_holder_found_by_the_name_claim_gets_the_reconnect_checks() -> TestResult {
    let mut core = make_core(mock_provider_response()?)?;
    core.named_leases = Arc::new(NameReadsLag(Default::default()));
    let LeaseResponse::Granted(holder) = core.handle_lease_request(named_request("holder-key")?).await else {
        return Err("fixture denied".into());
    };
    // The holder runs under software emulation; the request wants a native guest.
    let mut record = core
        .active_leases
        .get(&holder.lease_id)
        .await?
        .ok_or("the granted lease is missing")?;
    record.spec = with_spec_parts(record.spec, |parts| {
        parts.platform.guest = Some(trogon_sandbox_contract::GuestTarget {
            os: trogon_sandbox_contract::GuestOs::Darwin,
            architecture: trogon_sandbox_contract::GuestArchitecture::Arm64,
            execution_mode: Some(trogon_sandbox_contract::GuestExecutionMode::Emulated),
            accelerator: None,
        });
    })?;
    core.active_leases.put(&record).await?;
    let tenant = record.tenant.clone();
    let before = quota_usage(&core, &tenant).await?;

    let response = core.handle_lease_request(named_request("other-key")?).await;
    assert!(
        matches!(&response, LeaseResponse::Denied(LeaseError::InvalidSpec { reason }) if reason.contains("guest platform")),
        "{response:?}"
    );
    assert_eq!(quota_usage(&core, &tenant).await?, before);
    assert_eq!(core.active_leases.all().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_durable_create_that_finds_a_running_holder_by_claim_settles_and_returns_its_quota() -> TestResult {
    let bus = LaunchBus::new(false);
    let mut core = durable_core(bus.clone(), op_store(), "broker-a/1")?;
    core.named_leases = Arc::new(NameReadsLag(Default::default()));
    let mut request = named_request("holder-key")?;
    request.operation_id = Some(op_id("holder-create")?);
    let LeaseResponse::Granted(holder) = core.handle_lease_request(request).await else {
        return Err("fixture denied".into());
    };
    let tenant = make_request(vec![ProviderKind::Mock])?.tenant;
    let before = quota_usage(&core, &tenant).await?;

    let mut request = named_request("other-key")?;
    request.operation_id = Some(op_id("other-create")?);
    let response = tokio::time::timeout(Duration::from_secs(10), core.handle_lease_request(request)).await?;
    let LeaseResponse::Granted(existing) = response else {
        return Err(format!("the name resolves to the running holder: {response:?}").into());
    };
    assert_eq!(existing.lease_id, holder.lease_id);
    assert!(!existing.created.is_created());
    assert_eq!(quota_usage(&core, &tenant).await?, before, "the reservation went back");
    assert_eq!(bus.launches()?, 1);
    Ok(())
}

#[tokio::test]
async fn a_cached_grant_replayed_while_paused_keeps_the_verified_provider_features() -> TestResult {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let mut profile = default_capability_profile();
    profile.provider = ProviderKind::LocalDocker;
    profile.isolation.supports_command_cancellation = CapabilitySupport::Supported;
    registry
        .inject(worker_heartbeat(
            "docker-w1",
            ProviderKind::LocalDocker,
            profile.clone(),
        )?)
        .await;
    let core = make_core_with_registry(mock_provider_response()?, registry, true)?;
    let mut request = make_request(vec![ProviderKind::LocalDocker])?;
    request.idempotency_key = LeaseRequestKey::new("same-key")?;
    let LeaseResponse::Granted(first) = core.handle_lease_request(request.clone()).await else {
        return Err("first create must be granted".into());
    };
    let mut record = core
        .active_leases
        .get(&first.lease_id)
        .await?
        .ok_or("the granted lease is missing")?;
    record.status = LeaseStatus::Paused;
    core.active_leases.put(&record).await?;

    let response = core.handle_lease_request(request).await;
    let LeaseResponse::Granted(replayed) = response else {
        return Err(format!("the cached grant must be replayed: {response:?}").into());
    };
    assert_eq!(replayed.lease_id, first.lease_id);
    // Command cancellation needs a running lease to verify, so a paused one
    // does not advertise it.
    let expected: Vec<String> = profile
        .sdk_features()
        .into_iter()
        .map(|feature| feature.as_str().to_owned())
        .filter(|feature| feature != "command_cancellation" && feature != "command_launch_cancellation")
        .collect();
    assert!(expected.iter().any(|feature| feature == "pause_resume"), "{expected:?}");
    assert_eq!(replayed.capabilities, expected);
    Ok(())
}

/// Counts the reads of the wrapped store.
struct CountingLeases {
    inner: Arc<dyn ActiveLeaseStore>,
    gets: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl ActiveLeaseStore for CountingLeases {
    async fn get_or_insert(&self, record: &LeaseRecord) -> Result<LeaseRecord, ActiveLeaseStoreError> {
        self.inner.get_or_insert(record).await
    }
    async fn put(&self, record: &LeaseRecord) -> Result<(), ActiveLeaseStoreError> {
        self.inner.put(record).await
    }
    async fn get(&self, lease_id: &LeaseId) -> Result<Option<LeaseRecord>, ActiveLeaseStoreError> {
        self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.get(lease_id).await
    }
    async fn delete(&self, lease_id: &LeaseId) -> Result<bool, ActiveLeaseStoreError> {
        self.inner.delete(lease_id).await
    }
    async fn all(&self) -> Result<Vec<LeaseRecord>, ActiveLeaseStoreError> {
        self.inner.all().await
    }
    async fn touch(&self, lease_id: &LeaseId, at: SystemTime) -> Result<bool, ActiveLeaseStoreError> {
        self.inner.touch(lease_id, at).await
    }
    async fn replace_if_unchanged(
        &self,
        expected: &LeaseRecord,
        next: &LeaseRecord,
    ) -> Result<bool, ActiveLeaseStoreError> {
        self.inner.replace_if_unchanged(expected, next).await
    }
}

#[tokio::test]
async fn a_replayed_cached_grant_reads_the_active_record_once() -> TestResult {
    let mut core = make_core(mock_provider_response()?)?;
    let mut request = make_request(vec![ProviderKind::LocalDocker])?;
    request.idempotency_key = LeaseRequestKey::new("same-key")?;
    let LeaseResponse::Granted(first) = core.handle_lease_request(request.clone()).await else {
        return Err("first create must be granted".into());
    };
    let counting = Arc::new(CountingLeases {
        inner: core.active_leases.clone(),
        gets: std::sync::atomic::AtomicUsize::new(0),
    });
    core.active_leases = counting.clone();

    let response = core.handle_lease_request(request).await;
    let LeaseResponse::Granted(replayed) = response else {
        return Err(format!("the cached grant must be replayed: {response:?}").into());
    };
    assert_eq!(replayed.lease_id, first.lease_id);
    assert!(!replayed.created.is_created());
    assert_eq!(
        counting.gets.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the replay's liveness read also serves the provider features"
    );
    Ok(())
}

#[tokio::test]
async fn a_same_key_retry_whose_own_named_lease_is_pending_does_not_launch_again() -> TestResult {
    let bus = LaunchBus::new(true);
    let mut core = make_core_with_bus(bus.clone())?;
    use_targeted_worker(&mut core, ProviderKind::Fly).await?;
    core.idempotency = Arc::new(InMemoryIdempotencyStore::with_max_age(Duration::ZERO));
    let mut request = named_request("same-key")?;
    request.provider_pref = vec![ProviderKind::Fly];
    // The worker launched it, but the reply never came back.
    let first = tokio::time::timeout(Duration::from_millis(300), core.handle_lease_request(request.clone())).await;
    assert!(first.is_err(), "the first attempt never answered");
    let derived = derived_named_lease_id(&request.tenant, "workspace", "same-key");
    let record = core
        .active_leases
        .get(&derived)
        .await?
        .ok_or("the pending lease is missing")?;
    assert_eq!(record.status, LeaseStatus::Pending);

    // No cached grant answers the retry; its own attempt does.
    let response = core.handle_lease_request(request).await;
    assert!(
        matches!(&response, LeaseResponse::Denied(LeaseError::LeaseLaunching { lease_id, .. }) if *lease_id == derived),
        "{response:?}"
    );
    assert_eq!(bus.launches()?, 1);
    assert_eq!(core.active_leases.all().await?.len(), 1);
    Ok(())
}
