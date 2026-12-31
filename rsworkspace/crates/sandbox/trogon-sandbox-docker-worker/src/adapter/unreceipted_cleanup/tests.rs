//! A started attempt that recorded no receipt is cleaned up by the containers this worker labelled with its lease
//! and attempt.
#![allow(clippy::expect_used)]

use std::collections::HashMap;
use std::error::Error;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_nats::jetstream;
use bollard::Docker;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, ProviderLease, SandboxId, TenantId, WorkerId,
};
#[cfg(unix)]
use trogon_sandbox_contract::{HostMountAccess, RemoteMountSource, S3BucketName};
use trogon_sandbox_protocol::{AttemptLedger, AttemptPhase, WORKER_CLEANUP_REPLY_TIMEOUT};
use trogon_sandbox_providers::{
    CheckpointCreateSpec, CheckpointRestoreSpec, ContainerRunSpec, ContainerStartResult, DOCKER_LABEL_ATTEMPT_ID,
    DOCKER_LABEL_LEASE_ID, DOCKER_LABEL_OWNER, DockerEngine, DockerError, InspectStatus, LocalDockerProvider,
};
#[cfg(unix)]
use trogon_sandbox_volumes::{FuseMetrics, FuseMountConfig, FuseMountHandle, FuseMountManager, FusePlatform};

use super::super::deadline_tests::refused;
use super::super::{ActiveDockerLease, DockerWorkerProvider, build_oci_client, default_warm_pool_config};
use crate::digest_cache::DigestCache;
use crate::support_tests::{TestResult, lease_request};

const WORKER: &str = "docker-worker-1";
const OWNER: &str = "this-worker";
const LEASE: &str = "lease-1";

/// A container as the engine lists it: its id, owner label, lease label and attempt label.
struct Labelled {
    id: &'static str,
    owner: &'static str,
    lease: &'static str,
    attempt: &'static str,
}

impl Labelled {
    fn label(&self, key: &str) -> Option<&str> {
        match key {
            DOCKER_LABEL_OWNER => Some(self.owner),
            DOCKER_LABEL_LEASE_ID => Some(self.lease),
            DOCKER_LABEL_ATTEMPT_ID => Some(self.attempt),
            _ => None,
        }
    }
}

fn labelled(id: &'static str, owner: &'static str, lease: &'static str, attempt: &'static str) -> Labelled {
    Labelled {
        id,
        owner,
        lease,
        attempt,
    }
}

/// An engine that only lists, kills and removes containers. A sticky engine accepts removals without removing
/// anything.
#[derive(Default)]
struct Containers {
    listed: Mutex<Vec<Labelled>>,
    killed: Mutex<Vec<String>>,
    removed: Mutex<Vec<String>>,
    sticky: bool,
    list_delay: Option<Duration>,
    kill_delay: Option<Duration>,
    kill_release: Option<Arc<tokio::sync::Notify>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait::async_trait]
impl DockerEngine for Containers {
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        Ok(Some(image.to_owned()))
    }
    async fn create_and_start(&self, _: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        Err(refused("create"))
    }
    async fn inspect(&self, _: &str) -> Result<InspectStatus, DockerError> {
        Err(refused("inspect"))
    }
    async fn kill(&self, id: &str) -> Result<(), DockerError> {
        if let Some(release) = &self.kill_release {
            release.notified().await;
        }
        if let Some(delay) = self.kill_delay {
            tokio::time::sleep(delay).await;
        }
        locked(&self.killed).push(id.to_owned());
        Ok(())
    }
    async fn commit(&self, _: &str, _: &str, _: &str) -> Result<String, DockerError> {
        Err(refused("commit"))
    }
    async fn export_rootfs(&self, _: &str) -> Result<Vec<u8>, DockerError> {
        Err(refused("export"))
    }
    async fn import_rootfs(&self, _: &[u8], _: &str, _: &str) -> Result<String, DockerError> {
        Err(refused("import"))
    }
    async fn create_checkpoint_leave_running(&self, _: &str, _: &CheckpointCreateSpec) -> Result<(), DockerError> {
        Err(refused("checkpoint"))
    }
    async fn start_from_checkpoint(&self, _: &str, _: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        Err(refused("restore"))
    }
    async fn create_container_stopped(&self, _: ContainerRunSpec) -> Result<String, DockerError> {
        Err(refused("create"))
    }
    async fn list_by_labels(&self, labels: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        if let Some(delay) = self.list_delay {
            tokio::time::sleep(delay).await;
        }
        Ok(locked(&self.listed)
            .iter()
            .filter(|container| labels.iter().all(|(key, value)| container.label(key) == Some(*value)))
            .map(|container| container.id.to_owned())
            .collect())
    }
    async fn remove(&self, id: &str) -> Result<(), DockerError> {
        locked(&self.removed).push(id.to_owned());
        if !self.sticky {
            locked(&self.listed).retain(|container| container.id != id);
        }
        Ok(())
    }
}

/// A Docker API on which every container is already gone: each request is answered 404.
struct AbsentApi {
    endpoint: String,
    task: JoinHandle<()>,
}

impl Drop for AbsentApi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl AbsentApi {
    async fn start() -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                connections.spawn(async move {
                    let body = br#"{"message":"No such container"}"#;
                    let reply = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let mut request = Vec::new();
                    let mut chunk = [0; 1024];
                    while let Ok(read @ 1..) = stream.read(&mut chunk).await {
                        request.extend_from_slice(chunk.get(..read).unwrap_or_default());
                        while let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                            request.drain(..end + 4);
                            if stream.write_all(reply.as_bytes()).await.is_err()
                                || stream.write_all(body).await.is_err()
                            {
                                return;
                            }
                        }
                    }
                });
            }
        });
        Ok(Self { endpoint, task })
    }
}

struct Rig {
    _server: JetStreamTestServer,
    _directory: tempfile::TempDir,
    _api: AbsentApi,
    containers: Arc<Containers>,
    provider: Arc<DockerWorkerProvider>,
    ledger: Arc<AttemptLedger>,
}

impl Rig {
    async fn start(containers: Containers) -> Result<Self, Box<dyn Error>> {
        let server = JetStreamTestServer::start().await;
        let directory = tempfile::tempdir()?;
        let api = AbsentApi::start().await?;
        Self::assemble(server, directory, api, Arc::new(containers)).await
    }

    /// Stops this worker and starts it again on the same state directory and containers.
    async fn restarted(self) -> Result<Self, Box<dyn Error>> {
        let Self {
            _server: server,
            _directory: directory,
            _api: api,
            containers,
            provider,
            ledger,
        } = self;
        drop(provider);
        drop(ledger);
        Self::assemble(server, directory, api, containers).await
    }

    async fn assemble(
        server: JetStreamTestServer,
        directory: tempfile::TempDir,
        api: AbsentApi,
        containers: Arc<Containers>,
    ) -> Result<Self, Box<dyn Error>> {
        let inner = LocalDockerProvider::new(Arc::clone(&containers) as Arc<dyn DockerEngine>, "unused".into())
            .with_owner(OWNER);
        let ledger = Arc::new(AttemptLedger::open(
            directory.path().join("dispatch.sqlite"),
            ProviderKind::LocalDocker,
            Some(WorkerId::new(WORKER)?),
        )?);
        let mut provider = DockerWorkerProvider::new(
            inner,
            "unused".into(),
            jetstream::new(server.client().await),
            "unused".into(),
            WORKER.into(),
            build_oci_client(vec![])?,
            "docker.io".into(),
            None,
            Arc::new(DigestCache::new(8)),
            None,
            None,
            default_warm_pool_config(),
        )?
        .with_dispatch_ledger(Arc::clone(&ledger))?;
        provider.docker = Docker::connect_with_http(&api.endpoint, 10, bollard::API_DEFAULT_VERSION)?;
        Ok(Self {
            _server: server,
            _directory: directory,
            _api: api,
            containers,
            provider: Arc::new(provider),
            ledger,
        })
    }

    /// Starts `attempt` and fails it before it records a receipt.
    async fn fail_before_receipt(&self, attempt: &str) -> Result<LeaseAttemptIdentity, Box<dyn Error>> {
        let identity = identity(attempt)?;
        let failed = self
            .ledger
            .dispatch(&identity, &TenantId::new("acme")?, || async {
                Err::<ProviderLease, _>(anyhow::anyhow!("failed before the container existed"))
            })
            .await;
        assert!(failed.is_err(), "{failed:?}");
        Ok(identity)
    }

    async fn cleanup(&self, identity: &LeaseAttemptIdentity) -> Result<ProviderCleanupResponse, Box<dyn Error>> {
        let request = ProviderCleanupRequest {
            identity: identity.clone(),
            intent: CancelIntent::Release,
        };
        Ok(self.provider.cleanup_targeted(&request, &TenantId::new("acme")?).await)
    }

    /// Registers `container` for the lease as `attempt`'s, bound or not to its dispatch.
    async fn hold(&self, container: &str, attempt: &str, bound: bool) -> Result<(), Box<dyn Error>> {
        self.provider.active.lock().await.insert(
            LEASE.to_owned(),
            ActiveDockerLease {
                runtime_mount: None,
                registration_id: crate::fresh_id::fresh_id(),
                dispatch_target: Some(identity(attempt)?.target),
                dispatch_target_bound: bound,
                container_id: container.into(),
                snapshot_digest: None,
                snapshot_reference: None,
                memory_mib: 128,
                cpu: 1.0,
                policy_file_path: None,
                sidecar_id: None,
                exposed_port_endpoints: HashMap::new(),
                warm_pool_eligible: false,
                checkpoint_image: None,
                request: Box::new(lease_request(container)?),
            },
        );
        Ok(())
    }

    async fn held(&self) -> bool {
        self.provider.active.lock().await.contains_key(LEASE)
    }

    fn killed(&self) -> Vec<String> {
        locked(&self.containers.killed).clone()
    }

    fn removed(&self) -> Vec<String> {
        locked(&self.containers.removed).clone()
    }
}

fn identity(attempt: &str) -> Result<LeaseAttemptIdentity, Box<dyn Error>> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new(LEASE),
        provider: ProviderKind::LocalDocker,
        target: DispatchTarget {
            worker_id: WorkerId::new(WORKER)?,
            attempt_id: DispatchAttemptId::new(attempt)?,
            epoch: Some(LeaseEpoch::new(1)?),
        },
    })
}

fn containers(listed: Vec<Labelled>) -> Containers {
    Containers {
        listed: Mutex::new(listed),
        ..Containers::default()
    }
}

fn cleaned(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Cleaned { .. })
}

#[tokio::test]
async fn an_attempt_that_made_no_container_is_cleaned_up_without_a_removal() -> TestResult {
    let rig = Rig::start(Containers::default()).await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    let response = rig.cleanup(&identity).await?;

    assert!(cleaned(&response), "{response:?}");
    assert!(rig.removed().is_empty(), "{:?}", rig.removed());
    Ok(())
}

#[tokio::test]
async fn a_container_left_by_an_unreceipted_attempt_is_found_by_its_labels_and_removed() -> TestResult {
    let rig = Rig::start(containers(vec![
        labelled("left", OWNER, LEASE, "attempt-a"),
        labelled("another-workers", "another-worker", LEASE, "attempt-a"),
        labelled("another-leases", OWNER, "lease-2", "attempt-a"),
    ]))
    .await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    let response = rig.cleanup(&identity).await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.removed(), vec!["left".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_leaves_the_containers_of_another_attempt_of_the_lease() -> TestResult {
    let rig = Rig::start(containers(vec![
        labelled("own", OWNER, LEASE, "attempt-a"),
        labelled("another-attempts", OWNER, LEASE, "attempt-b"),
    ]))
    .await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    let response = rig.cleanup(&identity).await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.removed(), vec!["own".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_spares_the_container_another_registration_holds() -> TestResult {
    let rig = Rig::start(containers(vec![
        labelled("held", OWNER, LEASE, "attempt-b"),
        labelled("held-sidecar", OWNER, LEASE, "attempt-b"),
    ]))
    .await?;
    rig.hold("held", "attempt-b", true).await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    let response = rig.cleanup(&identity).await?;

    assert!(cleaned(&response), "{response:?}");
    assert!(rig.killed().is_empty(), "{:?}", rig.killed());
    assert!(rig.removed().is_empty(), "{:?}", rig.removed());
    assert!(rig.held().await);
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_tears_down_the_registration_its_attempt_left_unbound() -> TestResult {
    let rig = Rig::start(containers(vec![labelled("own", OWNER, LEASE, "attempt-a")])).await?;
    rig.hold("own", "attempt-a", false).await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    let response = rig.cleanup(&identity).await?;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(rig.killed(), vec!["own".to_owned()]);
    assert_eq!(rig.removed(), vec!["own".to_owned()]);
    assert!(!rig.held().await);
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_is_refused_while_a_labelled_container_remains() -> TestResult {
    let rig = Rig::start(Containers {
        sticky: true,
        ..containers(vec![labelled("stuck", OWNER, LEASE, "attempt-a")])
    })
    .await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    let response = rig.cleanup(&identity).await?;

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert_eq!(rig.removed(), vec!["stuck".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_returns_failed_before_the_broker_cleanup_reply_timeout() -> TestResult {
    let rig = Rig::start(Containers {
        list_delay: Some(WORKER_CLEANUP_REPLY_TIMEOUT + Duration::from_secs(10)),
        ..Containers::default()
    })
    .await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let response = rig.cleanup(&identity).await?;
    let elapsed = started.elapsed();
    tokio::time::resume();

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert!(
        elapsed < WORKER_CLEANUP_REPLY_TIMEOUT,
        "cleanup took {elapsed:?}, not less than the broker's {WORKER_CLEANUP_REPLY_TIMEOUT:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_returns_failed_before_the_broker_cleanup_reply_timeout_when_teardown_stalls()
-> TestResult {
    let rig = Rig::start(Containers {
        kill_delay: Some(WORKER_CLEANUP_REPLY_TIMEOUT + Duration::from_secs(10)),
        ..Containers::default()
    })
    .await?;
    rig.hold("held", "attempt-a", false).await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let response = rig.cleanup(&identity).await?;
    let elapsed = started.elapsed();
    tokio::time::resume();

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert!(
        elapsed < WORKER_CLEANUP_REPLY_TIMEOUT,
        "cleanup took {elapsed:?}, not less than the broker's {WORKER_CLEANUP_REPLY_TIMEOUT:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_returns_failed_before_the_broker_cleanup_reply_timeout_while_the_authority_gate_is_held()
-> TestResult {
    let rig = Rig::start(Containers::default()).await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;
    let gate = rig.provider.authority_gate(&identity.lease_id);
    let (holding, locked) = tokio::sync::oneshot::channel();
    let holder = tokio::spawn({
        let gate = Arc::clone(&gate);
        async move {
            let _guard = gate.lock_owned().await;
            let _ = holding.send(());
            std::future::pending::<()>().await;
        }
    });
    locked.await?;

    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let response = tokio::time::timeout(
        WORKER_CLEANUP_REPLY_TIMEOUT + Duration::from_secs(5),
        rig.cleanup(&identity),
    )
    .await??;
    let elapsed = started.elapsed();
    tokio::time::resume();
    holder.abort();

    assert!(
        matches!(
            &response,
            ProviderCleanupResponse::Failed { message, .. }
                if message.contains("waiting for the lease authority gate")
        ),
        "{response:?}"
    );
    assert!(
        elapsed < WORKER_CLEANUP_REPLY_TIMEOUT,
        "cleanup took {elapsed:?}, not less than the broker's {WORKER_CLEANUP_REPLY_TIMEOUT:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_unreceipted_cleanup_returns_failed_before_the_broker_cleanup_reply_timeout_while_the_ledger_gate_is_held()
-> TestResult {
    let rig = Rig::start(Containers::default()).await?;
    let target_identity = identity("attempt-a")?;
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
    let holder = tokio::spawn({
        let ledger = Arc::clone(&rig.ledger);
        let holder_identity = target_identity.clone();
        let tenant = TenantId::new("acme")?;
        async move {
            ledger
                .dispatch(&holder_identity, &tenant, || async move {
                    let _ = started_tx.send(());
                    let _ = finish_rx.await;
                    Err::<ProviderLease, _>(anyhow::anyhow!("holder stops after cleanup"))
                })
                .await
        }
    });
    started_rx.await.expect("holder acquires the ledger gate");

    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let response = tokio::time::timeout(
        WORKER_CLEANUP_REPLY_TIMEOUT + Duration::from_secs(5),
        rig.cleanup(&target_identity),
    )
    .await
    .expect("cleanup should return before the test deadline")?;
    let elapsed = started.elapsed();
    tokio::time::resume();
    holder.abort();
    drop(finish_tx);

    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert!(
        elapsed < WORKER_CLEANUP_REPLY_TIMEOUT,
        "cleanup took {elapsed:?}, not less than the broker's {WORKER_CLEANUP_REPLY_TIMEOUT:?}"
    );
    let states = rig.ledger.try_states().await?;
    assert_eq!(states.len(), 1, "{states:?}");
    assert_eq!(
        states.first().map(|state| state.identity.target.attempt_id.as_str()),
        Some("attempt-a")
    );
    assert_eq!(
        states.first().map(|state| state.phase),
        Some(AttemptPhase::CleanupRequested),
        "the cleanup mark must be durable before waiting for the gate"
    );
    Ok(())
}

#[cfg(unix)]
fn script(dir: &std::path::Path, name: &str, body: &str) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

#[cfg(unix)]
async fn mounted_handle(dir: &std::path::Path) -> Result<(FuseMountHandle, std::path::PathBuf), Box<dyn Error>> {
    let host = dir.join("mnt");
    std::fs::write(
        dir.join("mounts"),
        format!("mountpoint-s3 {} fuse.mountpoint-s3 rw 0 0\n", host.display()),
    )?;
    let config = FuseMountConfig {
        mount_s3_binary: script(dir, "mount-s3", "exit 0")?,
        platform: FusePlatform::Supported,
        ready_timeout: Duration::from_millis(200),
        ready_poll_interval: Duration::from_millis(10),
        mount_table: dir.join("mounts"),
        unmount_binary: script(dir, "fusermount", "exit 0")?,
        fallback_unmount_binary: script(dir, "umount", "exit 1")?,
        ..FuseMountConfig::default()
    };
    let manager = FuseMountManager::new(config, FuseMetrics::new()?);
    let source = RemoteMountSource::S3 {
        bucket: S3BucketName::new("bucket")?,
        prefix: String::new(),
    };
    let handle = manager.mount(&source, &host, HostMountAccess::ReadOnly).await?;
    Ok((handle, host))
}

#[cfg(unix)]
#[tokio::test]
async fn a_timed_out_unreceipted_teardown_finishes_and_clears_its_mark_and_fuse_mounts() -> TestResult {
    let kill_release = Arc::new(tokio::sync::Notify::new());
    let rig = Rig::start(Containers {
        kill_release: Some(Arc::clone(&kill_release)),
        ..Containers::default()
    })
    .await?;
    let fuse_dir = tempfile::tempdir()?;
    let (handle, host) = mounted_handle(fuse_dir.path()).await?;
    rig.provider
        .fuse_handles
        .lock()
        .await
        .insert(LEASE.to_owned(), vec![handle]);
    rig.hold("held", "attempt-a", false).await?;
    let identity = rig.fail_before_receipt("attempt-a").await?;

    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let response = rig.cleanup(&identity).await?;
    let elapsed = started.elapsed();
    assert!(
        matches!(response, ProviderCleanupResponse::Failed { .. }),
        "{response:?}"
    );
    assert!(
        elapsed < WORKER_CLEANUP_REPLY_TIMEOUT,
        "cleanup took {elapsed:?}, not less than the broker's {WORKER_CLEANUP_REPLY_TIMEOUT:?}"
    );
    assert!(
        rig.provider.tearing_down.lock().await.contains("held"),
        "the teardown should still be running when the reply deadline fires"
    );
    tokio::time::resume();
    kill_release.notify_one();

    let finished = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let marked = rig.provider.tearing_down.lock().await.contains("held");
            let active = rig.provider.active.lock().await.contains_key(LEASE);
            let handles = rig.provider.fuse_handles.lock().await.contains_key(LEASE);
            if !marked && !active && !handles && !host.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let marked = rig.provider.tearing_down.lock().await.contains("held");
    let active = rig.provider.active.lock().await.contains_key(LEASE);
    let handles = rig.provider.fuse_handles.lock().await.contains_key(LEASE);
    let killed = rig.killed();
    assert!(
        finished.is_ok(),
        "background teardown did not finish and clear its mark and FUSE mount: marked={marked} active={active} handles={handles} host_exists={} killed={killed:?}",
        host.exists()
    );
    Ok(())
}

#[tokio::test]
async fn a_restart_reports_a_lost_attempt_whose_cleanup_confirms_the_container_absent() -> TestResult {
    let rig = Rig::start(Containers::default()).await?;
    let identity = identity("attempt-a")?;
    let receipt = ProviderLease {
        sandbox_id: SandboxId::new("removed-by-the-sweep")?,
        evidence_subject: "unused".into(),
        worker_id: Some(identity.target.worker_id.clone()),
        attempt_id: Some(identity.target.attempt_id.clone()),
        epoch: identity.target.epoch,
    };
    rig.ledger
        .dispatch(&identity, &TenantId::new("acme")?, || async {
            Ok::<_, anyhow::Error>(receipt)
        })
        .await?;
    let rig = rig.restarted().await?;

    let lost = rig.ledger.lost_leases().await?;
    assert_eq!(
        lost.iter().map(|state| &state.identity).collect::<Vec<_>>(),
        vec![&identity]
    );
    assert!(
        !lost[0].backend_cleaned,
        "the startup sweep names no lease, so the cleanup checks Docker"
    );

    let response = rig.cleanup(&identity).await?;

    assert!(cleaned(&response), "{response:?}");
    assert!(rig.ledger.lost_leases().await?.is_empty());
    Ok(())
}
