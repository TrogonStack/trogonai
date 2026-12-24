//! Shared by the Docker-backed test binaries; each one uses a different subset.
#![allow(dead_code, reason = "shared test support; every binary uses a different subset")]

use std::collections::BTreeMap;
use std::sync::Arc;

use bollard::container::ListCheckpointsOptions;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use trogon_sandbox_contract::PollCommandResponse;

use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    BootMode, LeaseId, LeaseRequest, LeaseRequestKey, OciImageRef, Port, ProviderKind, SandboxImage, SandboxSpec,
    SandboxSpecParts, SandboxTags, TenantId, WorkspaceSource,
};
use trogon_sandbox_docker_worker::adapter::{self, DockerWorkerProvider};
use trogon_sandbox_docker_worker::digest_cache::DigestCache;
use trogon_sandbox_providers::{
    BollardEngine, BoundedDocker, DOCKER_LABEL_OWNER, DockerEngine, LifelineTie, LocalDockerProvider,
};
use trogon_sandbox_volumes::VolumeRegion;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const ALPINE_IMAGE: &str = "alpine:3.20";
/// The tag `devops/docker/images/trogon-sandbox-egress-proxy/Dockerfile` documents building.
pub const EGRESS_PROXY_IMAGE: &str = "trogon-sandbox-egress-proxy:dev";

/// Whether live checkpoint tests can run here. Podman's Docker-compatible API has no container checkpoint
/// endpoint, so this reports the skip and returns `false`. An engine that serves the endpoint returns `true`
/// whatever it answers, so its failures still fail the test.
pub async fn engine_has_checkpoint_endpoint() -> TestResult<bool> {
    let engine = BollardEngine::connect()?;
    engine.ensure_image(ALPINE_IMAGE).await?;
    // Docker also answers 404 for a container it does not have, so ask about one that exists.
    let body = ContainerCreateBody {
        image: Some(ALPINE_IMAGE.to_string()),
        ..Default::default()
    };
    let container = engine
        .client()
        .bounded_create_container(None::<CreateContainerOptions>, body)
        .await?
        .id;
    let listed = engine
        .client()
        .bounded_list_checkpoints(&container, None::<ListCheckpointsOptions>)
        .await;
    engine.remove(&container).await?;
    if let Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) = listed {
        eprintln!("skipped: this engine has no container checkpoint endpoint, as with Podman's Docker-compatible API");
        return Ok(false);
    }
    Ok(true)
}

/// A Docker engine whose containers go with this test process however it ends: each is labelled with the process
/// lifeline, so this process's exit cleanup or its watcher removes them, and the next test process reclaims any left
/// behind (`trogon_nats::test_support`). They keep their own PID namespaces, which restore targets and warm-pool
/// recycling need.
pub async fn engine() -> TestResult<BollardEngine> {
    let lifeline = trogon_nats::test_support::process_lifeline().await;
    Ok(BollardEngine::connect()?.with_test_lifeline(lifeline.to_owned(), LifelineTie::LabelOnly))
}

/// A provider on [`engine`].
pub async fn local_provider(egress_proxy_image: String) -> TestResult<LocalDockerProvider> {
    Ok(LocalDockerProvider::new(Arc::new(engine().await?), egress_proxy_image))
}

/// A fresh identifier in the ULID shape.
pub fn fresh_id() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut bits = uuid::Uuid::now_v7().as_u128();
    let mut text = [b'0'; 26];
    for slot in text.iter_mut().rev() {
        *slot = ALPHABET[(bits & 0x1f) as usize];
        bits >>= 5;
    }
    text.iter().map(|byte| char::from(*byte)).collect()
}

pub fn fresh_lease_id() -> LeaseId {
    LeaseId::new(fresh_id())
}

/// A lease request on the plain alpine image with the given
/// boot mode.
pub fn lease_request(tenant: &str, boot_mode: BootMode) -> TestResult<LeaseRequest> {
    lease_request_on_image(tenant, boot_mode, ALPINE_IMAGE)
}

/// Like [`lease_request`], on the given image reference.
pub fn lease_request_on_image(tenant: &str, boot_mode: BootMode, image: &str) -> TestResult<LeaseRequest> {
    lease_request_full(tenant, boot_mode, image, &[])
}

/// Like [`lease_request`], publishing the given container ports at create time.
pub fn lease_request_exposing(tenant: &str, boot_mode: BootMode, ports: &[u16]) -> TestResult<LeaseRequest> {
    lease_request_full(tenant, boot_mode, ALPINE_IMAGE, ports)
}

fn lease_request_full(tenant: &str, boot_mode: BootMode, image: &str, ports: &[u16]) -> TestResult<LeaseRequest> {
    let exposed_ports = ports
        .iter()
        .map(|port| Port::new(*port))
        .collect::<Result<Vec<_>, _>>()?;
    let spec = SandboxSpec::new(SandboxSpecParts {
        image: SandboxImage::Registry {
            reference: OciImageRef::parse_unqualified(image),
            pull_secret: None,
        },
        workspace: WorkspaceSource::empty(),
        env: BTreeMap::new(),
        cpu_seconds: std::num::NonZeroU32::MIN,
        memory_mib: std::num::NonZeroU32::new(256).ok_or("memory")?,
        snapshot_out: None,
        network_policy: None,
        mounts: vec![],
        drives: vec![],
        exposed_ports,
        boot_mode,
        working_dir: None,
        user: None,
        privileged: Default::default(),
        wasi_capabilities: None,
        fs_policy: None,
        secret_bindings: Default::default(),
        vault_binding: None,
        platform: Default::default(),
        idle_timeout_seconds: None,
        no_ttl: Default::default(),
        idle_policy: None,
        vcpu_millis: None,
        disk_mib: None,
        retention: Default::default(),
    })?;
    Ok(LeaseRequest {
        operation_id: None,
        tenant: TenantId::new(tenant)?,
        provider_pref: vec![ProviderKind::LocalDocker],
        spec,
        ttl_seconds: 300,
        idempotency_key: LeaseRequestKey::new(fresh_id())?,
        isolation_tier: None,
        host_imports: vec![],
        required_capabilities: None,
        prewarm: Default::default(),
        tags: SandboxTags::default(),
        name: None,
        persistent: Default::default(),
        native: None,
        region: None,
        fallback_regions: Vec::new(),
    })
}

/// A provider wired to a NATS container and the local Docker daemon. The server lives as long as the rig.
pub struct Rig {
    pub provider: Arc<DockerWorkerProvider>,
    pub server: JetStreamTestServer,
}

/// Removes every container this rig's provider labelled, so a test that fails or panics before its own cleanup,
/// or leaves containers in the warm pool, does not leave them running on the shared engine. Kills first: rootless
/// Podman's forced removal waits out the stop timeout of a process that ignores SIGTERM (#2840). Every pass lists
/// again even when the previous one was empty, because a lease or warm-pool start still in flight can land after an
/// empty listing (#3285).
impl Drop for Rig {
    fn drop(&mut self) {
        const PASSES: usize = 3;
        let Some(owner) = self.provider.inner.owner() else {
            return;
        };
        let filter = format!("label={DOCKER_LABEL_OWNER}={owner}");
        for pass in 0..PASSES {
            let ids = owned_container_ids(&filter);
            if ids.is_empty() && pass + 1 == PASSES {
                return;
            }
            if !ids.is_empty() {
                for verb in [["kill"].as_slice(), &["rm", "-f"]] {
                    let _ = std::process::Command::new("docker")
                        .args(verb)
                        .args(&ids)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
            if pass + 1 < PASSES {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }
}

/// The ids of every container the sweep's `label` filter matches, listed one state at a time: `docker ps -a` is a
/// compat listing, and rootless Podman fails every compat listing that includes a container stuck in `removing` with
/// no store entry (#3286, podman-container-tools/podman#30581). A state the engine does not have and refuses as a
/// filter, as Podman refuses `dead` and Docker `stopping`, is skipped.
fn owned_container_ids(filter: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for state in trogon_std::docker::LISTED_STATES {
        let listed = std::process::Command::new("docker")
            .args(["ps", "-aq", "--filter", filter, "--filter", &format!("status={state}")])
            .output();
        let Ok(listed) = listed else {
            continue;
        };
        if !listed.status.success() {
            let diagnostic = String::from_utf8_lossy(&listed.stderr);
            if !trogon_std::docker::is_absent_state_refusal_message(state, &diagnostic) {
                eprintln!("list owned containers in state {state}: {}", diagnostic.trim());
            }
            continue;
        }
        ids.extend(
            String::from_utf8_lossy(&listed.stdout)
                .split_whitespace()
                .map(str::to_owned),
        );
    }
    ids
}

impl std::ops::Deref for Rig {
    type Target = DockerWorkerProvider;

    fn deref(&self) -> &DockerWorkerProvider {
        &self.provider
    }
}

/// Starts NATS one test at a time so concurrent container starts do not race the Docker port publisher.
async fn start_nats() -> JetStreamTestServer {
    static STARTING: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _guard = STARTING.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;
    JetStreamTestServer::start().await
}

pub async fn build_provider(worker: &str) -> TestResult<Rig> {
    let server = start_nats().await;
    let nats_url = server.address().to_string();
    let inner = local_provider(EGRESS_PROXY_IMAGE.to_string())
        .await?
        .with_owner(format!("command-test-{}", fresh_id()));
    // The worker binary probes CPU limit support once at startup, before it serves a lease; do the same here so the
    // probe does not run inside the first lease and shift the timing the tests sample against.
    inner.engine().enforces_cpu_limit().await?;
    let provider = DockerWorkerProvider::new(
        inner,
        ALPINE_IMAGE.to_string(),
        server.jetstream().await,
        nats_url,
        format!("{worker}-worker"),
        adapter::build_oci_client(vec![])?,
        "docker.io".to_string(),
        None,
        Arc::new(DigestCache::new(8)),
        VolumeRegion::new("us-east-1").ok(),
        None,
        adapter::default_warm_pool_config(),
    )?;
    Ok(Rig {
        provider: Arc::new(provider),
        server,
    })
}

/// Polls a detached execution until it completes, failing on any other reply or when the deadline passes.
pub async fn wait_completed(
    provider: &DockerWorkerProvider,
    lease_id: &LeaseId,
    execution_id: &trogon_sandbox_contract::ExecutionId,
    limit: std::time::Duration,
) -> TestResult<trogon_sandbox_contract::CommandOutput> {
    let wait = async {
        loop {
            match provider.poll_command_for_lease(lease_id, execution_id).await {
                Some(PollCommandResponse::Completed(output)) => return Ok(output),
                Some(PollCommandResponse::Running) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                other => return Err(format!("unexpected poll response while waiting: {other:?}")),
            }
        }
    };
    Ok(tokio::time::timeout(limit, wait).await??)
}

/// Polls `probe` every 100 ms until it reports `Ok(value)`, and fails once `limit` passes. A probe that has not seen
/// the state yet returns `Err(observation)`; the failure names the `step` and the last observation, so a run says what
/// it was waiting for and what it saw instead of a bare `deadline has elapsed`. A probe that errors fails at once.
pub async fn wait_until<T, Fut>(step: &str, limit: std::time::Duration, mut probe: impl FnMut() -> Fut) -> TestResult<T>
where
    Fut: std::future::Future<Output = TestResult<Result<T, String>>>,
{
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let observation = match probe().await? {
            Ok(value) => return Ok(value),
            Err(observation) => observation,
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("{step} did not happen within {limit:?}; last saw: {observation}").into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// How long one exec, or a state that needs a few of them, may take on a loaded engine before a test fails: on a
/// loaded rootless Podman engine creating an exec took up to 12 s and its first output arrived up to 44 s after
/// creation (#3123). A wait that passes returns as soon as its state appears.
pub const LOADED_EXEC_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Counts the processes in the lease's container whose command line matches the `grep` pattern `cmdline_pattern`.
/// Each call is one exec, so its timeout is [`LOADED_EXEC_LIMIT`]: a shorter one failed the count, not the test.
pub async fn count_processes(
    provider: &DockerWorkerProvider,
    lease_id: &LeaseId,
    cmdline_pattern: &str,
) -> TestResult<usize> {
    let output = provider
        .run_command_for_lease(
            lease_id,
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "for c in /proc/[0-9]*/cmdline; do tr '\\0' ' ' < $c 2>/dev/null; echo; done | grep -c \"$0\"; true"
                    .to_string(),
                cmdline_pattern.to_string(),
            ],
            None,
            &trogon_sandbox_contract::CommandEnv::default(),
            u32::try_from(LOADED_EXEC_LIMIT.as_secs())?,
            None,
            trogon_sandbox_contract::StreamedOutput::Disabled,
            usize::MAX,
        )
        .await?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.trim().parse()?)
}

/// Waits until exactly `expected` processes in the lease's container match `cmdline_pattern`. Sampling stops after
/// [`LOADED_EXEC_LIMIT`], the same limit each sample's exec has, so the wait can end no sooner than one slow sample.
pub async fn wait_for_process_count(
    provider: &DockerWorkerProvider,
    lease_id: &LeaseId,
    cmdline_pattern: &str,
    expected: usize,
) -> TestResult {
    wait_until(
        &format!("{expected} process(es) matching {cmdline_pattern:?} in the container"),
        LOADED_EXEC_LIMIT,
        || async {
            let seen = count_processes(provider, lease_id, cmdline_pattern).await?;
            Ok(if seen == expected {
                Ok(())
            } else {
                Err(format!("{seen} process(es)"))
            })
        },
    )
    .await
}
