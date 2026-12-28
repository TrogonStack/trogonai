//! Warm pool reuse for snapshot leases.

mod docker_support;
mod zot_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use docker_support::{ALPINE_IMAGE, EGRESS_PROXY_IMAGE, TestResult, engine, fresh_id, fresh_lease_id};
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{Digest, LeaseRequest, OciArtifactRef};
use trogon_sandbox_docker_worker::adapter::DockerWorkerProvider;
use trogon_sandbox_docker_worker::warm_pool::{WarmContainer, WarmPool, WarmPoolConfig};
use trogon_sandbox_protocol::Provider;
use trogon_sandbox_providers::{
    BollardEngine, BoundedDocker, CheckpointCreateSpec, CheckpointRestoreSpec, ContainerRunSpec, ContainerStartResult,
    DockerEngine, DockerError, InspectStatus, LocalDockerProvider, WORKSPACE_MOUNT_PATH,
};
use zot_support::{
    Zot, build_registry_provider, build_registry_provider_on_inner, push_test_snapshot, snapshot_lease_request,
};

async fn lease_and_release(provider: &DockerWorkerProvider, req: &LeaseRequest) -> TestResult<Duration> {
    let lease_id = fresh_lease_id();
    let started = Instant::now();
    let lease = provider.lease(req, &lease_id).await?;
    let elapsed = started.elapsed();

    let status = provider.inner.engine().inspect(lease.sandbox_id.as_str()).await?;
    assert_eq!(status, InspectStatus::Running);

    provider.cancel(&lease_id).await?;
    Ok(elapsed)
}

/// Runs the refills requested so far until the pool holds `count` containers for `digest`.
async fn refill_to(provider: &DockerWorkerProvider, digest: &Digest, count: u32) -> TestResult {
    let cancel = CancellationToken::new();
    let filled = async {
        while provider.warm_pool_population().await.get(digest) != Some(&count) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::select! {
        () = provider.run_warm_pool_refills(&cancel) => Err("the refiller stopped on its own".into()),
        filled = tokio::time::timeout(Duration::from_secs(120), filled) => Ok(filled?),
    }
}

fn pool_config(max_per_digest: usize) -> WarmPoolConfig {
    WarmPoolConfig {
        enabled: true,
        max_pool_size_per_digest: max_per_digest,
        max_total_warm: 16,
        max_idle_seconds: 600,
    }
}

/// Whether a bollard reply is the daemon's not-found answer.
fn missing<T>(result: &Result<T, bollard::errors::Error>) -> bool {
    matches!(
        result,
        Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. })
    )
}

/// Takes `digest`'s pooled container out of the warm pool and destroys it, so no
/// container of this test still uses the image the snapshot was imported to.
async fn retire_pooled_container(
    provider: &DockerWorkerProvider,
    client: &bollard::Docker,
    digest: &Digest,
) -> TestResult {
    let warm = provider
        .warm_pool()
        .lock()
        .await
        .take(digest)
        .ok_or("the released snapshot lease was not pooled")?;
    provider.inner.engine().kill(&warm.container_id).await?;
    provider.inner.engine().remove(&warm.container_id).await?;
    // Wait for the container to be gone: an engine refuses to delete an image a
    // stopped container still references.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !missing(&client.bounded_inspect_container(&warm.container_id, None).await) {
        if Instant::now() >= deadline {
            return Err(format!("container {} was not removed", warm.container_id).into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_pool_reuses_containers_for_same_digest() -> TestResult {
    let zot = Zot::start().await?;
    let artifact_ref = push_test_snapshot(&zot, "snapshots/test/warm-pool").await?;
    let provider = build_registry_provider(&zot, pool_config(3)).await?;
    let req = snapshot_lease_request(&artifact_ref, "warm-pool-test")?;

    let cold_latency = lease_and_release(&provider, &req).await?;
    assert_eq!(
        provider.warm_pool_population().await.get(&artifact_ref.digest),
        Some(&1),
        "a release should return its container without waiting for the refill"
    );
    refill_to(&provider, &artifact_ref.digest, 3).await?;

    let mut warm_latencies = Vec::new();
    for _ in 0..3 {
        warm_latencies.push(lease_and_release(&provider, &req).await?);
    }

    assert_eq!(provider.warm_grab_count(), 3);
    assert_eq!(provider.cold_start_count(), 1);

    let warm_best = warm_latencies.iter().copied().min().ok_or("warm latencies")?;
    assert!(
        warm_best < cold_latency,
        "warm grab ({warm_best:?}) should beat cold start ({cold_latency:?})"
    );

    let population = provider.warm_pool_population().await;
    assert_eq!(
        population.get(&artifact_ref.digest),
        Some(&3),
        "pool should be full again after warm leases complete"
    );

    for _ in 0..3 {
        provider.warm_pool().lock().await.take(&artifact_ref.digest);
    }
    assert_eq!(provider.warm_pool_population().await.get(&artifact_ref.digest), None);

    lease_and_release(&provider, &req).await?;
    assert_eq!(provider.cold_start_count(), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_stops_the_container() -> TestResult {
    let zot = Zot::start().await?;
    let artifact_ref = push_test_snapshot(&zot, "snapshots/test/warm-pool-snapshot").await?;
    let provider = build_registry_provider(&zot, WarmPoolConfig::default()).await?;

    let req = snapshot_lease_request(&artifact_ref, "warm-pool-test")?;
    let lease_id = fresh_lease_id();
    let lease = provider.lease(&req, &lease_id).await?;
    assert_eq!(
        provider.inner.engine().inspect(lease.sandbox_id.as_str()).await?,
        InspectStatus::Running
    );

    let target = OciArtifactRef {
        registry: zot.registry.clone(),
        repository: "snapshots/test/manual-snapshot".to_string(),
        digest: artifact_ref.digest.clone(),
        artifact_type: artifact_ref.artifact_type,
    };
    let receipt = provider.snapshot(&lease_id, &target).await?;
    assert!(receipt.bytes > 0);

    let post_snapshot_status = provider.inner.engine().inspect(lease.sandbox_id.as_str()).await;
    assert!(
        !matches!(post_snapshot_status, Ok(InspectStatus::Running)),
        "container must not still be running after a manual snapshot"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_pool_reset_does_not_leak_state_across_tenants() -> TestResult {
    let zot = Zot::start().await?;
    let artifact_ref = push_test_snapshot(&zot, "snapshots/test/warm-pool-reset").await?;
    let provider = build_registry_provider(&zot, pool_config(1)).await?;

    let req_a = snapshot_lease_request(&artifact_ref, "warm-pool-test-tenant-a")?;
    let lease_a_id = fresh_lease_id();
    let lease_a = provider.lease(&req_a, &lease_a_id).await?;

    let marker_path = format!("{WORKSPACE_MOUNT_PATH}/tenant-a-secret.txt");
    let write_status = tokio::process::Command::new("docker")
        .args([
            "exec",
            lease_a.sandbox_id.as_str(),
            "sh",
            "-c",
            &format!("mkdir -p {WORKSPACE_MOUNT_PATH} && echo tenant-a-data > {marker_path}"),
        ])
        .status()
        .await?;
    assert!(
        write_status.success(),
        "writing marker file into tenant a workspace should succeed"
    );

    provider.cancel(&lease_a_id).await?;

    let req_b = snapshot_lease_request(&artifact_ref, "warm-pool-test-tenant-b")?;
    let lease_b_id = fresh_lease_id();
    let lease_b = provider.lease(&req_b, &lease_b_id).await?;

    assert_eq!(
        lease_b.sandbox_id, lease_a.sandbox_id,
        "tenant b should reuse the same warm-pool container tenant a released, not a fresh one"
    );

    let check_status = tokio::process::Command::new("docker")
        .args([
            "exec",
            lease_b.sandbox_id.as_str(),
            "sh",
            "-c",
            &format!("test -e {marker_path}"),
        ])
        .status()
        .await?;
    assert!(
        !check_status.success(),
        "tenant a's file must not be visible in tenant b's workspace after reset"
    );

    provider.cancel(&lease_b_id).await?;
    Ok(())
}

/// A lease for a digest the worker already imported, whose image the daemon no longer
/// has, imports the snapshot again instead of handing the launch a local-only tag that
/// no registry serves (#3651).
#[tokio::test(flavor = "multi_thread")]
async fn a_cached_snapshot_whose_image_was_removed_is_imported_again() -> TestResult {
    let zot = Zot::start().await?;
    let artifact_ref = push_test_snapshot(&zot, "snapshots/test/warm-pool-image-gone").await?;
    let provider = build_registry_provider(&zot, WarmPoolConfig::default()).await?;
    let req = snapshot_lease_request(&artifact_ref, "warm-pool-image-gone")?;

    let lease_a_id = fresh_lease_id();
    provider.lease(&req, &lease_a_id).await?;
    provider.cancel(&lease_a_id).await?;
    let client = engine().await?.client().clone();
    // The release pooled the container; retire it so no container of this test
    // still uses the imported image, as on a host whose image prune removed it.
    retire_pooled_container(&provider, &client, &artifact_ref.digest).await?;

    // The tag the worker imports a snapshot under, derived from this test's unique digest.
    let tag = format!(
        "trogon-sandbox-restore:restored-{}",
        artifact_ref.digest.as_str().replace(':', "-")
    );

    // Only this test's own image is removed, never a shared one: the tag must point at an
    // image that is not the shared base, and carry no other tag but this digest's.
    let imported = client.bounded_inspect_image(&tag).await?;
    let imported_id = imported.id.ok_or("the imported snapshot image has no id")?;
    let base_id = client
        .bounded_inspect_image(ALPINE_IMAGE)
        .await?
        .id
        .ok_or("the base image has no id")?;
    assert_ne!(imported_id, base_id, "the tag must hold this test's imported image");
    let tags = imported.repo_tags.unwrap_or_default();
    assert!(
        tags.iter()
            .all(|listed| { listed.strip_prefix("docker.io/library/").unwrap_or(listed) == tag }),
        "the imported image must carry only its digest's tag, not {tags:?}"
    );

    // A host-side prune: no container uses the image any more, so this removes it.
    let options = bollard::query_parameters::RemoveImageOptionsBuilder::new()
        .force(false)
        .noprune(true)
        .build();
    client.bounded_remove_image(&tag, Some(options), None).await?;
    assert!(
        missing(&client.bounded_inspect_image(&tag).await),
        "the fixture must remove the imported image before the second lease"
    );

    let lease_b_id = fresh_lease_id();
    let lease_b = provider.lease(&req, &lease_b_id).await?;

    assert_eq!(
        provider.inner.engine().inspect(lease_b.sandbox_id.as_str()).await?,
        InspectStatus::Running,
        "the second lease must run after the removed image was imported again"
    );
    assert!(
        !missing(&client.bounded_inspect_image(&tag).await),
        "the worker must reimport the digest's image instead of pulling its local-only tag"
    );

    provider.cancel(&lease_b_id).await?;
    retire_pooled_container(&provider, &client, &artifact_ref.digest).await?;
    Ok(())
}

#[tokio::test]
async fn warm_pool_population_tracks_idle_containers() -> TestResult {
    let mut pool = WarmPool::new(WarmPoolConfig {
        max_pool_size_per_digest: 2,
        ..WarmPoolConfig::default()
    });
    let digest = Digest::new(format!("sha256:{}", "b".repeat(64)))?;
    pool.insert(WarmContainer::new(
        "c1".to_string(),
        digest.clone(),
        "img:1".to_string(),
    ));
    let pop = pool.population();
    assert_eq!(pop.get(&digest), Some(&1));
    Ok(())
}

/// An engine whose daemon removes the restored snapshot image right after the restore
/// resolved its identity: the prune lands between the restore's check and the launch's
/// final pull decision.
struct PruneAfterRestore {
    inner: BollardEngine,
    client: bollard::Docker,
    tag: String,
    armed: AtomicBool,
}

impl PruneAfterRestore {
    fn new(inner: BollardEngine, tag: String) -> Self {
        let client = inner.client().clone();
        Self {
            inner,
            client,
            tag,
            armed: AtomicBool::new(true),
        }
    }
}

#[async_trait::async_trait]
impl DockerEngine for PruneAfterRestore {
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        let identity = self.inner.image_identity(image).await?;
        if identity.is_some() && image == self.tag && self.armed.swap(false, Ordering::SeqCst) {
            let options = bollard::query_parameters::RemoveImageOptionsBuilder::new()
                .force(false)
                .noprune(true)
                .build();
            self.client
                .bounded_remove_image(&self.tag, Some(options), None)
                .await
                .map_err(|source| DockerError::Api {
                    operation: "remove_image",
                    source,
                })?;
        }
        Ok(identity)
    }
    async fn ensure_image(&self, image: &str) -> Result<(), DockerError> {
        self.inner.ensure_image(image).await
    }
    async fn enforces_cpu_limit(&self) -> Result<bool, DockerError> {
        self.inner.enforces_cpu_limit().await
    }
    async fn create_and_start(&self, spec: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        self.inner.create_and_start(spec).await
    }
    async fn inspect(&self, id: &str) -> Result<InspectStatus, DockerError> {
        self.inner.inspect(id).await
    }
    async fn kill(&self, id: &str) -> Result<(), DockerError> {
        self.inner.kill(id).await
    }
    async fn commit(&self, id: &str, repo: &str, tag: &str) -> Result<String, DockerError> {
        self.inner.commit(id, repo, tag).await
    }
    async fn export_rootfs(&self, id: &str) -> Result<Vec<u8>, DockerError> {
        self.inner.export_rootfs(id).await
    }
    async fn import_rootfs(&self, tar: &[u8], repo: &str, tag: &str) -> Result<String, DockerError> {
        self.inner.import_rootfs(tar, repo, tag).await
    }
    async fn create_checkpoint_leave_running(&self, id: &str, spec: &CheckpointCreateSpec) -> Result<(), DockerError> {
        self.inner.create_checkpoint_leave_running(id, spec).await
    }
    async fn start_from_checkpoint(&self, id: &str, spec: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        self.inner.start_from_checkpoint(id, spec).await
    }
    async fn create_container_stopped(&self, spec: ContainerRunSpec) -> Result<String, DockerError> {
        self.inner.create_container_stopped(spec).await
    }
    async fn list_by_labels(&self, labels: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        self.inner.list_by_labels(labels).await
    }
    async fn remove(&self, id: &str) -> Result<(), DockerError> {
        self.inner.remove(id).await
    }
}

/// An engine that holds the next warm-container start after creating it, so the test can
/// fill the freed warm-pool slot with a release while the refill is still in flight.
struct BlockNextStart {
    inner: BollardEngine,
    armed: AtomicBool,
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
    started_id: std::sync::Mutex<Option<String>>,
}

impl BlockNextStart {
    fn new(inner: BollardEngine) -> Self {
        Self {
            inner,
            armed: AtomicBool::new(false),
            entered: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
            started_id: std::sync::Mutex::new(None),
        }
    }

    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    fn started_id(&self) -> Option<String> {
        self.started_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait::async_trait]
impl DockerEngine for BlockNextStart {
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        self.inner.image_identity(image).await
    }
    async fn ensure_image(&self, image: &str) -> Result<(), DockerError> {
        self.inner.ensure_image(image).await
    }
    async fn enforces_cpu_limit(&self) -> Result<bool, DockerError> {
        self.inner.enforces_cpu_limit().await
    }
    async fn create_and_start(&self, spec: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        let result = self.inner.create_and_start(spec).await?;
        if self.armed.swap(false, Ordering::SeqCst) {
            self.started_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .replace(result.container_id.clone());
            self.entered.add_permits(1);
            let _permit = self.release.acquire().await;
        }
        Ok(result)
    }
    async fn inspect(&self, id: &str) -> Result<InspectStatus, DockerError> {
        self.inner.inspect(id).await
    }
    async fn kill(&self, id: &str) -> Result<(), DockerError> {
        self.inner.kill(id).await
    }
    async fn commit(&self, id: &str, repo: &str, tag: &str) -> Result<String, DockerError> {
        self.inner.commit(id, repo, tag).await
    }
    async fn export_rootfs(&self, id: &str) -> Result<Vec<u8>, DockerError> {
        self.inner.export_rootfs(id).await
    }
    async fn import_rootfs(&self, tar: &[u8], repo: &str, tag: &str) -> Result<String, DockerError> {
        self.inner.import_rootfs(tar, repo, tag).await
    }
    async fn create_checkpoint_leave_running(&self, id: &str, spec: &CheckpointCreateSpec) -> Result<(), DockerError> {
        self.inner.create_checkpoint_leave_running(id, spec).await
    }
    async fn start_from_checkpoint(&self, id: &str, spec: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        self.inner.start_from_checkpoint(id, spec).await
    }
    async fn create_container_stopped(&self, spec: ContainerRunSpec) -> Result<String, DockerError> {
        self.inner.create_container_stopped(spec).await
    }
    async fn list_by_labels(&self, labels: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        self.inner.list_by_labels(labels).await
    }
    async fn remove(&self, id: &str) -> Result<(), DockerError> {
        self.inner.remove(id).await
    }
}

/// A refill starts a container, but a release fills the freed slot before the refill
/// publishes it. The refill must keep the container the release returned and dispose its
/// own unused start instead of evicting the released container.
#[tokio::test(flavor = "multi_thread")]
async fn a_refill_that_finishes_after_a_release_fills_the_slot_keeps_the_pooled_container() -> TestResult {
    let zot = Zot::start().await?;
    let artifact_ref = push_test_snapshot(&zot, "snapshots/test/warm-pool-refill-race").await?;
    let blocking = Arc::new(BlockNextStart::new(engine().await?));
    let inner = LocalDockerProvider::new(
        Arc::clone(&blocking) as Arc<dyn DockerEngine>,
        EGRESS_PROXY_IMAGE.to_string(),
    )
    .with_owner(format!("zot-test-{}", fresh_id()));
    let provider = build_registry_provider_on_inner(&zot, inner, pool_config(2)).await?;
    let req = snapshot_lease_request(&artifact_ref, "warm-pool-refill-race")?;

    let lease_a_id = fresh_lease_id();
    let lease_b_id = fresh_lease_id();
    let lease_a = provider.lease(&req, &lease_a_id).await?;
    let lease_b = provider.lease(&req, &lease_b_id).await?;

    let cancel = CancellationToken::new();
    let refiller = tokio::spawn({
        let provider = Arc::clone(&provider.provider);
        let cancel = cancel.clone();
        async move { provider.run_warm_pool_refills(&cancel).await }
    });

    blocking.arm();
    provider.cancel(&lease_a_id).await?;
    let _entered = tokio::time::timeout(Duration::from_secs(120), blocking.entered.acquire())
        .await
        .map_err(|_| "the warm refill did not start a container in time")?
        .map_err(|_| "the warm refill start barrier closed")?;
    provider.cancel(&lease_b_id).await?;
    blocking.release.add_permits(1);

    let new_id = blocking
        .started_id()
        .ok_or("the warm refill did not record the container it started")?;
    let client = engine().await?.client().clone();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let a_running = matches!(
            client.bounded_inspect_container(lease_a.sandbox_id.as_str(), None).await,
            Ok(ref inspected) if inspected.state.as_ref().and_then(|state| state.running) == Some(true)
        );
        let b_running = matches!(
            client.bounded_inspect_container(lease_b.sandbox_id.as_str(), None).await,
            Ok(ref inspected) if inspected.state.as_ref().and_then(|state| state.running) == Some(true)
        );
        let new_absent = missing(&client.bounded_inspect_container(&new_id, None).await);
        if new_absent || !a_running || !b_running {
            assert!(
                a_running && b_running && new_absent,
                "a refill that finishes after a release fills the slot must dispose its unused start and keep the pooled container: \
                 a_running={a_running} b_running={b_running} new_absent={new_absent}"
            );
            break;
        }
        if Instant::now() >= deadline {
            return Err("the refill outcome did not settle in time".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    cancel.cancel();
    let _ = refiller.await;
    for _ in 0..2 {
        retire_pooled_container(&provider, &client, &artifact_ref.digest).await?;
    }
    Ok(())
}

/// The whole error chain, since a provider error's own `Display` is only its outermost context.
fn whole_chain(error: &(dyn std::error::Error + '_)) -> String {
    let mut rendered = String::new();
    let mut current = Some(error);
    while let Some(error) = current {
        rendered.push_str(&error.to_string());
        rendered.push_str(" | ");
        current = error.source();
    }
    rendered
}

/// A prune that lands after the restore resolved the image identity and before the launch
/// asks the engine for it fails the lease without any registry pull attempt: the launch is
/// pinned to the daemon's immutable identity, which no registry can serve. The kept digest
/// cache entry recovers on the next lease (#3651).
#[tokio::test(flavor = "multi_thread")]
async fn an_image_removed_after_the_restore_fails_the_launch_without_a_pull() -> TestResult {
    let zot = Zot::start().await?;
    let artifact_ref = push_test_snapshot(&zot, "snapshots/test/warm-pool-launch-window").await?;
    let tag = format!(
        "trogon-sandbox-restore:restored-{}",
        artifact_ref.digest.as_str().replace(':', "-")
    );
    let pruning = PruneAfterRestore::new(engine().await?, tag.clone());
    let inner = LocalDockerProvider::new(
        Arc::new(pruning) as Arc<dyn DockerEngine>,
        EGRESS_PROXY_IMAGE.to_string(),
    )
    .with_owner(format!("zot-test-{}", fresh_id()));
    let provider = build_registry_provider_on_inner(&zot, inner, WarmPoolConfig::default()).await?;
    let req = snapshot_lease_request(&artifact_ref, "warm-pool-launch-window")?;

    let failed_id = fresh_lease_id();
    let error = provider
        .lease(&req, &failed_id)
        .await
        .err()
        .ok_or("a lease whose pinned image was pruned before launch must fail")?;
    let rendered = whole_chain(&error);

    assert!(
        rendered.contains("no registry can serve it"),
        "the launch must refuse the missing local identity instead of pulling: {rendered}"
    );
    let client = engine().await?.client().clone();
    assert!(
        missing(&client.bounded_inspect_image(&tag).await),
        "the prune must have removed the restored image before launch"
    );

    let lease_b_id = fresh_lease_id();
    let lease_b = provider.lease(&req, &lease_b_id).await?;

    assert_eq!(
        provider.inner.engine().inspect(lease_b.sandbox_id.as_str()).await?,
        InspectStatus::Running,
        "the next lease must reimport the pruned image and run"
    );
    assert!(
        !missing(&client.bounded_inspect_image(&tag).await),
        "the next lease must import the restored image again"
    );

    provider.cancel(&lease_b_id).await?;
    retire_pooled_container(&provider, &client, &artifact_ref.digest).await?;
    Ok(())
}
