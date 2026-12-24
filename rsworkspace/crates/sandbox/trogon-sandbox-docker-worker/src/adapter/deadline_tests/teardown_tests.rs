use super::*;
use crate::adapter::deferred_removal::Removal;
use crate::adapter::lease_operations::exit_is_reportable;

/// Records, at each kill, whether the container was marked as tearing down.
struct MarkProbe {
    inner: CommandEngine,
    tearing_down: Arc<tokio::sync::Mutex<HashSet<String>>>,
    marked_at_kill: Arc<std::sync::Mutex<Vec<bool>>>,
    /// Leaves a killed container present and stopped, as a slow auto-remove does.
    stop_only: bool,
}

#[async_trait::async_trait]
impl DockerEngine for MarkProbe {
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        Ok(Some(image.to_owned()))
    }
    async fn create_and_start(&self, spec: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        self.inner.create_and_start(spec).await
    }
    async fn inspect(&self, id: &str) -> Result<InspectStatus, DockerError> {
        self.inner.inspect(id).await
    }
    async fn kill(&self, id: &str) -> Result<(), DockerError> {
        let marked = self.tearing_down.lock().await.contains(id);
        self.marked_at_kill
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(marked);
        self.inner.kill(id).await?;
        if self.stop_only {
            self.inner.0.resource_present.store(true, Ordering::SeqCst);
        }
        Ok(())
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

async fn teardown_marks(cleanup_fails: bool) -> Result<(Vec<bool>, bool, bool), Box<dyn Error>> {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    api.remote.cleanup_fails.store(cleanup_fails, Ordering::SeqCst);
    let tearing_down = Arc::new(tokio::sync::Mutex::new(HashSet::new()));
    let marked_at_kill = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = MarkProbe {
        inner: CommandEngine(api.remote.clone()),
        tearing_down: Arc::clone(&tearing_down),
        marked_at_kill: Arc::clone(&marked_at_kill),
        stop_only: false,
    };
    let (mut provider, lease) = provider_with(&api, server.client().await, Arc::new(engine)).await?;
    provider.tearing_down = Arc::clone(&tearing_down);
    let result = provider.cancel_locked(&lease).await;
    let still_marked = tearing_down.lock().await.contains("command-fixture");
    api.shutdown().await?;
    let marks = marked_at_kill
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Ok((marks, result.is_ok(), still_marked))
}

#[tokio::test]
async fn a_container_is_marked_tearing_down_while_its_kill_runs() -> TestResult {
    let (marks, torn_down, still_marked) = teardown_marks(false).await?;
    assert_eq!(marks, vec![true]);
    assert!(torn_down);
    assert!(!still_marked, "the mark outlived the teardown");
    Ok(())
}

#[tokio::test]
async fn a_failed_teardown_clears_its_mark() -> TestResult {
    let (marks, torn_down, still_marked) = teardown_marks(true).await?;
    assert_eq!(marks, vec![true]);
    assert!(!torn_down);
    assert!(!still_marked, "a failed teardown left its container marked");
    Ok(())
}

/// A provider whose kills leave the container stopped but not yet removed.
pub(super) async fn stopped_but_present(
    api: &DockerApi,
    client: async_nats::Client,
) -> Result<(DockerWorkerProvider, LeaseId), Box<dyn Error>> {
    let engine = MarkProbe {
        inner: CommandEngine(api.remote.clone()),
        tearing_down: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
        marked_at_kill: Arc::new(std::sync::Mutex::new(Vec::new())),
        stop_only: true,
    };
    provider_with(api, client, Arc::new(engine)).await
}

#[tokio::test]
async fn a_deferred_teardown_returns_once_the_container_has_stopped() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = stopped_but_present(&api, server.client().await).await?;
    let torn_down = tokio::time::timeout(
        Duration::from_secs(5),
        provider.teardown_container_with(&lease, "command-fixture", None, Removal::Defer),
    )
    .await;
    let still_present = api.remote.resource_present.load(Ordering::SeqCst);
    api.shutdown().await?;
    assert!(matches!(torn_down, Ok(Ok(()))), "{torn_down:?}");
    assert!(
        still_present,
        "the fixture removed the container before the teardown returned"
    );
    Ok(())
}

#[tokio::test]
async fn a_deferred_cleanup_keeps_its_checkpoint_image_until_the_container_is_gone() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = stopped_but_present(&api, server.client().await).await?;
    let digest = Digest::new(format!("sha256:{}", "a".repeat(64)))?;
    let image = provider.checkpoint_images.acquire(&digest);
    let tag = provider.checkpoint_images.temporary_tag(provider.docker.clone());
    image
        .get_or_init(|| async {
            crate::checkpoint::images::LoadedImage {
                image: tag.name.clone(),
                tag: Some(tag),
            }
        })
        .await;
    provider
        .active
        .lock()
        .await
        .get_mut(lease.as_str())
        .ok_or("the fixture lease is not active")?
        .checkpoint_image = Some(image);

    provider.cancel_locked_with(&lease, Removal::Defer).await?;
    let released = !provider.active.lock().await.contains_key(lease.as_str());
    tokio::time::sleep(DEFERRED_REMOVAL_POLL).await;
    let early = locked(&api.remote.image_removals).clone();
    api.remote.resource_present.store(false, Ordering::SeqCst);
    let removals = until(|| async {
        let removals = locked(&api.remote.image_removals).clone();
        (!removals.is_empty()).then_some(removals)
    })
    .await;
    api.shutdown().await?;
    assert!(released, "the cleanup kept the lease");
    assert!(
        early.is_empty(),
        "the image was removed while its container was present"
    );
    assert_eq!(removals?, vec![false]);
    Ok(())
}

#[tokio::test]
async fn a_deferred_cleanup_holds_the_lease_until_its_sidecar_stops() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    api.remote.sidecar_running.store(true, Ordering::SeqCst);
    let (provider, lease) = stopped_but_present(&api, server.client().await).await?;
    provider
        .active
        .lock()
        .await
        .get_mut(lease.as_str())
        .ok_or("the fixture lease is not active")?
        .sidecar_id = Some("sidecar-fixture".into());
    let cleanup = provider.cancel_locked_with(&lease, Removal::Defer);
    tokio::pin!(cleanup);
    let early = tokio::time::timeout(Duration::from_secs(1), &mut cleanup).await;
    let held = provider.active.lock().await.contains_key(lease.as_str());
    api.remote.sidecar_running.store(false, Ordering::SeqCst);
    // Both are still present: the fixture refuses any removal, as Docker does mid-removal.
    let finished = tokio::time::timeout(Duration::from_secs(5), &mut cleanup).await;
    let released = !provider.active.lock().await.contains_key(lease.as_str());
    api.shutdown().await?;
    assert!(
        early.is_err() && held,
        "the cleanup released the lease while its sidecar ran"
    );
    assert!(matches!(finished, Ok(Ok(()))), "{finished:?}");
    assert!(released, "the cleanup kept the lease");
    Ok(())
}

/// An exact-ID removal event can confirm a teardown while its inspection hangs.
/// The mark must still stay until the caller retires the lease.
#[tokio::test]
async fn an_event_confirmed_teardown_keeps_its_mark_until_the_lease_is_retired() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    api.remote.stop_answers.store(0, Ordering::SeqCst);
    *locked(&api.remote.removal_event_id) = Some("command-fixture".into());
    let (provider, lease) = stopped_but_present(&api, server.client().await).await?;
    let teardown = tokio::time::timeout(
        Duration::from_secs(5),
        provider.teardown_container_with(&lease, "command-fixture", None, Removal::Confirm),
    )
    .await;
    let held = provider.active.lock().await.contains_key(lease.as_str());
    let marked = provider.tearing_down.lock().await.contains("command-fixture");
    api.shutdown().await?;
    assert!(matches!(teardown, Ok(Ok(()))), "{teardown:?}");
    assert!(held, "the teardown retired the lease");
    assert!(
        marked,
        "the exit watcher could report an intentional teardown as a crash before the lease was retired"
    );
    Ok(())
}

#[tokio::test]
async fn a_deferred_cleanup_keeps_its_mark_until_the_lease_is_released() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = stopped_but_present(&api, server.client().await).await?;
    // Holds the cleanup between its teardown and the lease's release.
    let blocked = provider.controlled_executions.lock().await;
    let cleanup = provider.cancel_locked_with(&lease, Removal::Defer);
    tokio::pin!(cleanup);
    let early = tokio::time::timeout(Duration::from_secs(1), &mut cleanup).await;
    let held = provider.active.lock().await.contains_key(lease.as_str());
    let marked = provider.tearing_down.lock().await.contains("command-fixture");
    drop(blocked);
    let finished = tokio::time::timeout(Duration::from_secs(5), &mut cleanup).await;
    let still_marked = provider.tearing_down.lock().await.contains("command-fixture");
    api.shutdown().await?;
    assert!(early.is_err() && held, "the cleanup released the lease early");
    assert!(marked, "the exit watcher could see a held, unmarked, stopped container");
    assert!(matches!(finished, Ok(Ok(()))), "{finished:?}");
    assert!(!still_marked, "the mark outlived the lease");
    Ok(())
}

/// A release drops the lease, then its mark. A watcher that had read the lease
/// before the release must not then read the cleared mark.
#[tokio::test]
async fn a_release_during_the_watchers_check_is_not_reported_as_a_crash() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let mut marks = provider.tearing_down.lock().await;
    marks.insert("command-fixture".to_owned());
    let check = exit_is_reportable(
        &provider.active,
        &provider.tearing_down,
        lease.as_str(),
        "command-fixture",
    );
    tokio::pin!(check);
    let early = tokio::time::timeout(Duration::from_millis(50), &mut check).await;
    provider.active.lock().await.remove(lease.as_str());
    marks.remove("command-fixture");
    drop(marks);
    let reportable = check.await;
    api.shutdown().await?;
    assert!(early.is_err(), "the check did not wait for the mark");
    assert!(!reportable, "a released lease was reported as a crash");
    Ok(())
}

#[tokio::test]
async fn a_confirmed_teardown_still_waits_for_the_container_to_disappear() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    let (provider, lease) = stopped_but_present(&api, server.client().await).await?;
    let teardown = provider.teardown_container_with(&lease, "command-fixture", None, Removal::Confirm);
    tokio::pin!(teardown);
    let early = tokio::time::timeout(Duration::from_secs(1), &mut teardown).await;
    api.remote.resource_present.store(false, Ordering::SeqCst);
    let finished = tokio::time::timeout(Duration::from_secs(5), &mut teardown).await;
    api.shutdown().await?;
    assert!(
        early.is_err(),
        "the teardown returned while the container was still present"
    );
    assert!(matches!(finished, Ok(Ok(()))), "{finished:?}");
    Ok(())
}

#[tokio::test]
async fn a_deferred_teardown_still_waits_for_a_running_container_to_stop() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    api.remote.cleanup_ack_only.store(true, Ordering::SeqCst);
    api.remote.running.store(true, Ordering::SeqCst);
    let (provider, lease) = provider(&api, server.client().await).await?;
    let teardown = provider.teardown_container_with(&lease, "command-fixture", None, Removal::Defer);
    tokio::pin!(teardown);
    let early = tokio::time::timeout(Duration::from_secs(1), &mut teardown).await;
    api.remote.running.store(false, Ordering::SeqCst);
    let finished = tokio::time::timeout(Duration::from_secs(5), &mut teardown).await;
    api.shutdown().await?;
    assert!(
        early.is_err(),
        "the teardown returned while the container was still running"
    );
    assert!(matches!(finished, Ok(Ok(()))), "{finished:?}");
    Ok(())
}

async fn absence_after_the_budget_is_spent(container_present: bool) -> Result<anyhow::Result<()>, Box<dyn Error>> {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::ApiError).await?;
    api.remote.resource_present.store(container_present, Ordering::SeqCst);
    let (provider, _) = provider(&api, server.client().await).await?;
    let confirmed = disposal_deadline::DEADLINE
        .scope(
            tokio::time::Instant::now(),
            provider.confirm_container_absence("command-fixture"),
        )
        .await;
    api.shutdown().await?;
    Ok(confirmed)
}

#[tokio::test]
async fn a_spent_budget_still_confirms_a_container_that_is_gone() -> TestResult {
    absence_after_the_budget_is_spent(false).await??;
    Ok(())
}

#[tokio::test]
async fn a_spent_budget_still_fails_a_container_that_is_present() -> TestResult {
    assert!(absence_after_the_budget_is_spent(true).await?.is_err());
    Ok(())
}
