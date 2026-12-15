use super::*;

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
