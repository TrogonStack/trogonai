use super::*;

#[tokio::test]
async fn ordinary_retry_preserves_expired_current_record_and_denies() -> TestResult {
    let fixture = OrdinaryJournalFixture::new().await?;
    let mut current = fixture.journal.clone();
    current.deadline = SystemTime::UNIX_EPOCH;
    fixture.core.active_leases.put(&current).await?;
    let response = fixture.retry_preserving(&current).await?;
    assert!(
        matches!(response, LeaseResponse::Denied(_)),
        "expired current record granted: {response:?}"
    );
    Ok(())
}

/// A paused lease keeps its reap time in `deadline` and can still resume, so
/// a retry past that time is told the lease is not running, not that its key
/// is spent.
#[tokio::test]
async fn ordinary_retry_of_a_paused_lease_past_its_reap_time_keeps_the_key() -> TestResult {
    let fixture = OrdinaryJournalFixture::new().await?;
    let mut paused = fixture.journal.clone();
    paused.status = LeaseStatus::Paused;
    paused.deadline = SystemTime::UNIX_EPOCH;
    fixture.core.active_leases.put(&paused).await?;
    let response = fixture.retry_preserving(&paused).await?;
    assert_eq!(
        response,
        LeaseResponse::Denied(LeaseError::LeaseNotRunning {
            lease_id: paused.lease_id.clone()
        })
    );
    Ok(())
}

async fn expire_journal(fixture: &mut OrdinaryJournalFixture) -> anyhow::Result<()> {
    let original = fixture.journal.clone();
    fixture.journal.deadline = SystemTime::UNIX_EPOCH;
    assert!(
        fixture
            .core
            .idempotency
            .replace_attempt(
                &fixture.request.tenant,
                &fixture.request.idempotency_key,
                &original,
                &fixture.journal
            )
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn ordinary_retry_does_not_insert_a_known_expired_absent_journal() -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    expire_journal(&mut fixture).await?;
    assert!(fixture.core.active_leases.delete(&fixture.journal.lease_id).await?);
    let response = fixture.core.handle_lease_request(fixture.request.clone()).await;
    let current = fixture.core.active_leases.get(&fixture.journal.lease_id).await?;
    let journal = fixture
        .core
        .idempotency
        .get_attempt(&fixture.request.tenant, &fixture.request.idempotency_key)
        .await?
        .ok_or("journal missing")?;
    assert_eq!(journal, fixture.journal);
    assert_eq!(fixture.bus.dispatches.load(Ordering::SeqCst), 1);
    assert!(
        current.is_none(),
        "known expired journal recreated an active projection: {current:?}"
    );
    assert!(
        matches!(response, LeaseResponse::Denied(_)),
        "known expired journal granted: {response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn ordinary_retry_uses_current_extension_over_stale_journal_expiry() -> TestResult {
    let mut fixture = OrdinaryJournalFixture::new().await?;
    let current = fixture.journal.clone();
    expire_journal(&mut fixture).await?;
    let response = fixture.retry_preserving(&current).await?;
    let LeaseResponse::Granted(granted) = response else {
        return Err(format!("current live extension denied: {response:?}").into());
    };
    assert_eq!(granted.deadline, current.deadline);
    Ok(())
}

#[derive(Clone, Copy)]
enum UnboundedIndex {
    Present,
    Missing,
}

async fn assert_unbounded_replay(index: UnboundedIndex) -> TestResult {
    let fixture =
        OrdinaryJournalFixture::configured(Arc::new(InMemoryActiveLeaseStore::new()), LeaseTtl::Unbounded).await?;
    assert!(fixture.journal.spec.no_ttl().is_unbounded());
    assert!(fixture.journal.deadline > SystemTime::now() + Duration::from_secs(365 * 24 * 60 * 60));
    if matches!(index, UnboundedIndex::Missing) {
        assert!(fixture.core.active_leases.delete(&fixture.journal.lease_id).await?);
    }
    let response = fixture.retry_preserving(&fixture.journal).await?;
    let LeaseResponse::Granted(granted) = response else {
        return Err(format!("unbounded effective deadline denied: {response:?}").into());
    };
    assert_eq!(granted.deadline, fixture.journal.deadline);
    assert_eq!(granted.created, LeaseCreation::Existing);
    Ok(())
}

#[tokio::test]
async fn ordinary_retry_preserves_the_effective_no_ttl_deadline() -> TestResult {
    assert_unbounded_replay(UnboundedIndex::Present).await
}

#[tokio::test]
async fn ordinary_retry_restores_a_missing_no_ttl_index_with_its_effective_deadline() -> TestResult {
    assert_unbounded_replay(UnboundedIndex::Missing).await
}
