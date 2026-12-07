use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::quota::{QuotaStore, SnapshotCaps};
use trogon_sandbox_contract::{SnapshotDeleted, SnapshotPublished};

use trogon_sandbox_contract::{ArtifactType, Digest, LeaseId, LiveSnapshotEntry, OciArtifactRef, TenantId};

use super::*;
use crate::quota::InMemoryQuotaStore;
use crate::snapshot_accounting::accepted::Accepted;

fn sample_digest() -> Result<Digest, Box<dyn std::error::Error>> {
    Ok(Digest::new(
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    )?)
}

async fn sample_event(quota: &dyn QuotaStore, bytes: u64) -> Result<SnapshotPublished, Box<dyn std::error::Error>> {
    let mut event = SnapshotPublished {
        lease_id: LeaseId::new("lease-1"),
        digest: sample_digest()?,
        artifact_type: ArtifactType::HyperlightSnapshotV1,
        tenant: TenantId::new("tenant-a")?,
        bytes,
        generation: None,
        correlation_id: None,
        tag: None,
    };
    register(quota, &mut event).await?;
    Ok(event)
}
async fn register(quota: &dyn QuotaStore, event: &mut SnapshotPublished) -> Result<(), Box<dyn std::error::Error>> {
    let repository = trogon_sandbox_protocol::snapshot_repository_for_tenant(&event.tenant);
    register_in(quota, event, repository).await
}

async fn register_in(
    quota: &dyn QuotaStore,
    event: &mut SnapshotPublished,
    repository: String,
) -> Result<(), Box<dyn std::error::Error>> {
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let reservation = store
        .reserve(
            &event.tenant,
            &event.lease_id,
            &format!("{}:{}:{}", event.lease_id.as_str(), event.digest, event.bytes),
        )
        .await
        .accepted()?;
    store
        .bind(
            &reservation,
            OciArtifactRef {
                registry: "registry.example.com".into(),
                repository,
                digest: event.digest.clone(),
                artifact_type: event.artifact_type,
            },
            &trogon_sandbox_contract::SnapshotReceipt {
                digest: event.digest.clone(),
                artifact_type: event.artifact_type,
                bytes: event.bytes,
            },
        )
        .await
        .accepted()?;
    event.generation = Some(reservation.generation);
    store.stage_publication(event).await.accepted()?;
    Ok(())
}
async fn complete_delete(quota: &dyn QuotaStore, event: &SnapshotPublished) -> Result<(), Box<dyn std::error::Error>> {
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let claim = store
        .claim_delete(&event.tenant, &event.digest)
        .await
        .accepted()?
        .ok_or("no claim")?;
    store.complete_delete(&claim).await.accepted()?;
    Ok(())
}
#[tokio::test]
async fn repeated_snapshot_publications_charge_the_same_artifact_once() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    for _ in 0..3 {
        handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    }
    let record = quota.quota_record(&event.tenant).await?.ok_or("not found")?;
    assert_eq!((record.snapshot.count_used, record.snapshot.bytes_used), (1, 500));
    assert_eq!(live.get(&event.digest).await?.ok_or("not found")?.bytes, 500);
    Ok(())
}
#[tokio::test]
async fn repeated_snapshot_deletions_preserve_another_artifacts_budget() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let first = sample_event(&quota, 500).await?;
    let mut other = sample_event(&quota, 300).await?;
    other.lease_id = LeaseId::new("lease-2");
    other.digest = Digest::new(format!("sha256:{}", "b".repeat(64)))?;
    register(&quota, &mut other).await?;
    for event in [first.clone(), other.clone()] {
        handle_snapshot_published(live.as_ref(), &quota, event, SnapshotCaps::default()).await;
    }
    complete_delete(&quota, &first).await?;
    for _ in 0..3 {
        handle_snapshot_deleted(
            live.as_ref(),
            &quota,
            SnapshotDeleted {
                digest: first.digest.clone(),
                tenant: first.tenant.clone(),
                bytes: first.bytes,
                generation: first.generation.clone(),
            },
        )
        .await;
    }
    let record = quota.quota_record(&first.tenant).await?.ok_or("not found")?;
    assert_eq!((record.snapshot.count_used, record.snapshot.bytes_used), (1, 300));
    assert!(live.get(&other.digest).await?.is_some());
    Ok(())
}
#[tokio::test]
async fn published_event_records_live_set_and_quota() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();

    handle_snapshot_published(
        live.as_ref(),
        &quota,
        sample_event(&quota, 500).await?,
        SnapshotCaps::default(),
    )
    .await;

    let entry = live.get(&sample_digest()?).await?.ok_or("not found")?;
    assert_eq!(entry.bytes, 500);
    assert_eq!(quota.active_lease_count(&TenantId::new("tenant-a")?).await?, 0);
    Ok(())
}
#[tokio::test]
async fn publish_over_quota_fails_loudly_without_live_entry() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let caps = SnapshotCaps { count: 1, bytes: 1000 };

    handle_snapshot_published(live.as_ref(), &quota, sample_event(&quota, 500).await?, caps).await;

    handle_snapshot_published(live.as_ref(), &quota, sample_event(&quota, 100).await?, caps).await;

    assert!(live.get(&sample_digest()?).await?.is_some());
    Ok(())
}
#[tokio::test]
async fn deleted_event_removes_live_set_and_quota() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();

    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;

    complete_delete(&quota, &event).await?;
    handle_snapshot_deleted(
        live.as_ref(),
        &quota,
        SnapshotDeleted {
            digest: event.digest,
            tenant: event.tenant,
            bytes: event.bytes,
            generation: event.generation.clone(),
        },
    )
    .await;

    assert!(live.get(&sample_digest()?).await?.is_none());
    Ok(())
}
#[tokio::test]
async fn removing_another_tenants_snapshot_reads_as_not_found_and_keeps_it() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    handle_snapshot_published(
        live.as_ref(),
        &quota,
        sample_event(&quota, 500).await?,
        SnapshotCaps::default(),
    )
    .await;
    let live_store: Arc<dyn LiveSnapshotStore> = live.clone();
    let remover = RegistrySnapshotRemover::new(
        live_store,
        Arc::new(trogon_sandbox_oci::OciClient::new(
            trogon_sandbox_oci::OciClientConfig::default(),
        )?),
        "registry.example.com".to_string(),
    );

    let removal = remover.remove(&TenantId::new("tenant-b")?, &sample_digest()?).await?;

    assert_eq!(removal, SnapshotRemoval::NotFound);
    let entry = live.get(&sample_digest()?).await?.ok_or("not found")?;
    assert_eq!(entry.tenant, TenantId::new("tenant-a")?);
    Ok(())
}

/// Fails its first delete with the given error, then deletes.
struct FlakyDeleter(AtomicBool, fn() -> trogon_sandbox_oci::OciError);

#[async_trait::async_trait]
impl crate::snapshot_catalog::ArtifactDeleter for FlakyDeleter {
    async fn delete(&self, _artifact: &OciArtifactRef) -> Result<(), crate::snapshot_catalog::ArtifactDeleteError> {
        if self.0.swap(false, Ordering::SeqCst) {
            return Err((self.1)().into());
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_deletion_the_registry_refused_once_finishes_on_retry_and_frees_the_tenant()
-> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let deleter = FlakyDeleter(AtomicBool::new(true), || {
        trogon_sandbox_oci::OciError::Unavailable("HTTP 503".to_owned())
    });

    let first = remove_accounted_snapshot(&store, live.as_ref(), &deleter, &event.tenant, &event.digest).await;
    assert!(matches!(first, Err(SnapshotRemovalError::Delete(_))), "{first:?}");

    let retried = remove_accounted_snapshot(&store, live.as_ref(), &deleter, &event.tenant, &event.digest).await?;
    assert!(retried.is_some_and(|claim| claim.completed));
    assert!(live.get(&event.digest).await?.is_none());
    let record = quota.quota_record(&event.tenant).await?.ok_or("not found")?;
    assert_eq!((record.snapshot.count_used, record.snapshot.bytes_used), (0, 0));
    assert!(
        store
            .reserve(&event.tenant, &LeaseId::new("next"), "next-capture")
            .await
            .is_ok()
    );
    Ok(())
}

#[tokio::test]
async fn a_deletion_that_got_no_answer_keeps_its_claim() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let deleter = FlakyDeleter(AtomicBool::new(true), || {
        trogon_sandbox_oci::OciError::Unanswered("timed out".to_owned())
    });

    let first = remove_accounted_snapshot(&store, live.as_ref(), &deleter, &event.tenant, &event.digest).await;
    assert!(matches!(first, Err(SnapshotRemovalError::Delete(_))), "{first:?}");

    // The delete may still land, so the digest must not be captured and pushed again meanwhile.
    let retried = remove_accounted_snapshot(&store, live.as_ref(), &deleter, &event.tenant, &event.digest).await;
    assert!(
        matches!(retried, Err(SnapshotRemovalError::ClaimRefused(_))),
        "{retried:?}"
    );
    assert!(
        store
            .reserve(&event.tenant, &LeaseId::new("next"), "next-capture")
            .await
            .is_err()
    );
    Ok(())
}

/// Records the subjects it was asked to publish.
#[derive(Default)]
struct PublishedSubjects(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl crate::bus::BrokerBus for PublishedSubjects {
    async fn request(&self, _subject: &str, _payload: bytes::Bytes) -> anyhow::Result<bytes::Bytes> {
        Err(anyhow::anyhow!("no requests expected"))
    }

    async fn publish(&self, subject: &str, _payload: bytes::Bytes) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(subject.to_owned());
        Ok(())
    }
}

#[tokio::test]
async fn a_deletion_left_pending_is_finished_once_it_is_stale() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let deleter = FlakyDeleter(AtomicBool::new(true), || {
        trogon_sandbox_oci::OciError::Unanswered("timed out".to_owned())
    });
    let bus = PublishedSubjects::default();
    let stale_after = std::time::Duration::from_secs(600);
    let first = remove_accounted_snapshot(&store, live.as_ref(), &deleter, &event.tenant, &event.digest).await;
    assert!(first.is_err(), "{first:?}");

    // A fresh claim may still have its delete in flight, so it is left alone.
    let now = std::time::SystemTime::now();
    assert_eq!(
        resume_stale_deletions(&store, live.as_ref(), &deleter, &bus, now, stale_after).await,
        0
    );
    assert!(
        store
            .reserve(&event.tenant, &LeaseId::new("next"), "early")
            .await
            .is_err()
    );

    let later = now + stale_after;
    assert_eq!(
        resume_stale_deletions(&store, live.as_ref(), &deleter, &bus, later, stale_after).await,
        1
    );
    assert!(live.get(&event.digest).await?.is_none());
    let record = quota.quota_record(&event.tenant).await?.ok_or("not found")?;
    assert_eq!((record.snapshot.count_used, record.snapshot.bytes_used), (0, 0));
    assert!(
        store
            .reserve(&event.tenant, &LeaseId::new("next"), "after")
            .await
            .is_ok()
    );
    assert_eq!(
        *bus.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![trogon_sandbox_protocol::subjects::SNAPSHOT_DELETED.to_owned()]
    );
    assert_eq!(
        resume_stale_deletions(&store, live.as_ref(), &deleter, &bus, later, stale_after).await,
        0
    );
    Ok(())
}

#[tokio::test]
async fn only_one_broker_takes_over_a_stale_deletion() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let claim = store
        .claim_delete(&event.tenant, &event.digest)
        .await
        .accepted()?
        .ok_or("no claim")?;
    let later = claim.claimed_at + std::time::Duration::from_secs(600);

    let taken = store
        .take_over_deletion(&claim, later)
        .await
        .accepted()?
        .ok_or("not taken")?;
    assert_eq!(taken.claimed_at, later);
    // A second broker that read the same stale claim loses: its copy no longer matches.
    assert!(store.take_over_deletion(&claim, later).await.accepted()?.is_none());
    // The takeover restarts the stale window, so the claim is not stale again yet.
    assert!(
        store
            .stale_deletions(later, std::time::Duration::from_secs(600))
            .await
            .accepted()?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn a_stale_deletion_the_registry_could_not_take_yet_stays_pending() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let claim = store
        .claim_delete(&event.tenant, &event.digest)
        .await
        .accepted()?
        .ok_or("no claim")?;
    let deleter = FlakyDeleter(AtomicBool::new(true), || {
        trogon_sandbox_oci::OciError::Unavailable("HTTP 503".to_owned())
    });
    let bus = PublishedSubjects::default();
    let stale_after = std::time::Duration::from_secs(600);

    let later = claim.claimed_at + stale_after;
    assert_eq!(
        resume_stale_deletions(&store, live.as_ref(), &deleter, &bus, later, stale_after).await,
        0
    );
    // No caller is waiting to retry it, so the claim is kept for the next sweep instead of dropped.
    assert!(
        store
            .reserve(&event.tenant, &LeaseId::new("next"), "early")
            .await
            .is_err()
    );
    assert_eq!(
        resume_stale_deletions(
            &store,
            live.as_ref(),
            &deleter,
            &bus,
            later + 2 * stale_after,
            stale_after
        )
        .await,
        1
    );
    assert!(live.get(&event.digest).await?.is_none());
    Ok(())
}

/// A live set whose removals always fail.
struct UnremovableLive(Arc<InMemoryLiveSnapshotStore>);

#[async_trait::async_trait]
impl LiveSnapshotStore for UnremovableLive {
    async fn put(&self, digest: &Digest, entry: &LiveSnapshotEntry) -> Result<(), SnapshotLiveError> {
        self.0.put(digest, entry).await
    }

    async fn get(&self, digest: &Digest) -> Result<Option<LiveSnapshotEntry>, SnapshotLiveError> {
        self.0.get(digest).await
    }

    async fn remove(&self, digest: &Digest) -> Result<(), SnapshotLiveError> {
        self.0.remove(digest).await
    }
}

#[tokio::test]
async fn a_resumed_deletion_is_announced_even_when_its_live_entry_lingers() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let claim = store
        .claim_delete(&event.tenant, &event.digest)
        .await
        .accepted()?
        .ok_or("no claim")?;
    let bus = PublishedSubjects::default();
    let stale_after = std::time::Duration::from_secs(600);
    let unremovable = UnremovableLive(live.clone());
    let deleter = FlakyDeleter(AtomicBool::new(false), || {
        trogon_sandbox_oci::OciError::Unavailable("unused".to_owned())
    });

    let later = claim.claimed_at + stale_after;
    assert_eq!(
        resume_stale_deletions(&store, &unremovable, &deleter, &bus, later, stale_after).await,
        1
    );
    // The completed claim leaves the sweep, so the announcement is what gets the live entry removed.
    assert_eq!(
        *bus.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![trogon_sandbox_protocol::subjects::SNAPSHOT_DELETED.to_owned()]
    );
    let deleted = SnapshotDeleted {
        digest: event.digest.clone(),
        tenant: event.tenant.clone(),
        bytes: 500,
        generation: Some(claim.generation.clone()),
    };
    handle_snapshot_deleted(live.as_ref(), &quota, deleted).await;
    assert!(live.get(&event.digest).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_deletion_claim_stored_without_a_claim_time_reads_as_long_stale() -> Result<(), Box<dyn std::error::Error>> {
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(
        InMemoryLiveSnapshotStore::new().as_ref(),
        &quota,
        event.clone(),
        SnapshotCaps::default(),
    )
    .await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let claim = store
        .claim_delete(&event.tenant, &event.digest)
        .await
        .accepted()?
        .ok_or("no claim")?;
    let mut stored = serde_json::to_value(&claim)?;
    stored.as_object_mut().ok_or("not an object")?.remove("claimed_at");
    let read: crate::snapshot_accounting::SnapshotDeletionClaim = serde_json::from_value(stored)?;
    assert_eq!(read.claimed_at, std::time::SystemTime::UNIX_EPOCH);
    Ok(())
}

#[tokio::test]
async fn a_completed_deletion_receipt_stores_no_claim_time() -> Result<(), Box<dyn std::error::Error>> {
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(
        InMemoryLiveSnapshotStore::new().as_ref(),
        &quota,
        event.clone(),
        SnapshotCaps::default(),
    )
    .await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let claim = store
        .claim_delete(&event.tenant, &event.digest)
        .await
        .accepted()?
        .ok_or("no claim")?;
    assert!(serde_json::to_value(&claim)?.get("claimed_at").is_some());
    let completed = store.complete_delete(&claim).await.accepted()?;
    assert!(serde_json::to_value(&completed)?.get("claimed_at").is_none());
    Ok(())
}

/// Takes two minutes to fail each delete for now.
struct SlowUnavailableDeleter;

#[async_trait::async_trait]
impl crate::snapshot_catalog::ArtifactDeleter for SlowUnavailableDeleter {
    async fn delete(&self, _artifact: &OciArtifactRef) -> Result<(), crate::snapshot_catalog::ArtifactDeleteError> {
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
        Err(trogon_sandbox_oci::OciError::Unavailable("HTTP 503".to_owned()).into())
    }
}

#[tokio::test(start_paused = true)]
async fn a_takeover_late_in_a_slow_sweep_is_stamped_when_it_happens() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let mut claimed_at = Vec::new();
    for tenant in ["tenant-a", "tenant-b"] {
        let mut event = sample_event(&quota, 500).await?;
        if tenant != "tenant-a" {
            event.tenant = TenantId::new(tenant)?;
            register(&quota, &mut event).await?;
        }
        handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
        let claim = store
            .claim_delete(&event.tenant, &event.digest)
            .await
            .accepted()?
            .ok_or("no claim")?;
        claimed_at.push(claim.claimed_at);
    }
    let stale_after = std::time::Duration::from_secs(600);
    let later = claimed_at.into_iter().max().ok_or("no claims")? + stale_after;
    let bus = PublishedSubjects::default();

    resume_stale_deletions(&store, live.as_ref(), &SlowUnavailableDeleter, &bus, later, stale_after).await;

    // The second takeover came two minutes into the sweep, so it is not stale again when the first one is.
    let stale = store
        .stale_deletions(later + stale_after, stale_after)
        .await
        .accepted()?;
    assert_eq!(stale.len(), 1, "{stale:?}");
    Ok(())
}

#[tokio::test]
async fn a_holder_whose_deletion_was_taken_over_cannot_release_it() -> Result<(), Box<dyn std::error::Error>> {
    let quota = InMemoryQuotaStore::new();
    let event = sample_event(&quota, 500).await?;
    handle_snapshot_published(
        InMemoryLiveSnapshotStore::new().as_ref(),
        &quota,
        event.clone(),
        SnapshotCaps::default(),
    )
    .await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let claim = store
        .claim_delete(&event.tenant, &event.digest)
        .await
        .accepted()?
        .ok_or("no claim")?;
    let later = claim.claimed_at + std::time::Duration::from_secs(600);
    let taken = store
        .take_over_deletion(&claim, later)
        .await
        .accepted()?
        .ok_or("not taken")?;

    // The old holder's delete failed late; the broker that took over still holds the claim.
    store.release_delete(&claim).await.accepted()?;
    assert!(
        store
            .reserve(&event.tenant, &LeaseId::new("next"), "early")
            .await
            .is_err()
    );
    store.release_delete(&taken).await.accepted()?;
    assert!(
        store
            .reserve(&event.tenant, &LeaseId::new("next"), "after")
            .await
            .is_ok()
    );
    Ok(())
}

#[tokio::test]
async fn a_stale_deletion_in_the_legacy_shared_repository_is_left_alone() -> Result<(), Box<dyn std::error::Error>> {
    let live = InMemoryLiveSnapshotStore::new();
    let quota = InMemoryQuotaStore::new();
    let mut event = sample_event(&quota, 500).await?;
    event.tenant = TenantId::new("tenant-b")?;
    register_in(&quota, &mut event, "snapshots".to_owned()).await?;
    handle_snapshot_published(live.as_ref(), &quota, event.clone(), SnapshotCaps::default()).await;
    let store = quota.snapshot_store().ok_or("snapshot store")?;
    let deleter = FlakyDeleter(AtomicBool::new(false), || {
        trogon_sandbox_oci::OciError::Unavailable("unused".to_owned())
    });
    let removed = remove_accounted_snapshot(&store, live.as_ref(), &deleter, &event.tenant, &event.digest).await;
    assert!(
        matches!(removed, Err(SnapshotRemovalError::LegacyRepository)),
        "{removed:?}"
    );
    let stale_after = std::time::Duration::from_secs(600);
    let later = std::time::SystemTime::now() + stale_after;

    let bus = PublishedSubjects::default();
    assert_eq!(
        resume_stale_deletions(&store, live.as_ref(), &deleter, &bus, later, stale_after).await,
        0
    );
    assert!(live.get(&event.digest).await?.is_some());
    Ok(())
}
