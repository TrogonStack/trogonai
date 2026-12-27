//! A throwaway OCI registry container plus helpers shared by the snapshot tests.
#![allow(dead_code, reason = "shared test support; every binary uses a different subset")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use testcontainers_modules::testcontainers::{ContainerAsync, GenericImage, core::IntoContainerPort};
use trogon_nats::test_support::{JetStreamTestServer, published_port, start_tied};
use trogon_sandbox_contract::{
    BootMode, LeaseId, LeaseRequest, LeaseRequestKey, OciArtifactRef, OciImageRef, ProviderKind, SandboxImage,
    SandboxSpec, SandboxSpecParts, SandboxTags, TenantId, WorkspaceSource,
};
use trogon_sandbox_docker_worker::adapter::{self, DockerWorkerProvider};
use trogon_sandbox_docker_worker::digest_cache::DigestCache;
use trogon_sandbox_docker_worker::snapshot::{gzip_tar, push_rootfs_artifact};
use trogon_sandbox_docker_worker::warm_pool::WarmPoolConfig;
use trogon_sandbox_docker_worker::{CheckpointKey, CheckpointKeys, CheckpointPolicy};
use trogon_sandbox_oci::{OciClient, OciClientConfig, RegistryHost};
use trogon_sandbox_providers::{ContainerRunSpec, DockerEngine, LocalDockerProvider};
use trogon_sandbox_volumes::VolumeRegion;
use trogon_std::ContainerFixtureError;

use crate::docker_support::{ALPINE_IMAGE, Rig, TestResult, fresh_id};

const REGISTRY_PORT: u16 = 5000;
/// What a start may take in all: the lifeline container, the image pull, and the registry container. `start_tied`
/// bounds only some of these, and the pull not at all. A healthy start takes seconds.
const START_LIMIT: Duration = Duration::from_secs(600);
const READY_LIMIT: Duration = Duration::from_secs(120);

/// A registry container that is removed when dropped, even if the test fails.
pub struct Zot {
    _container: ContainerAsync<GenericImage>,
    pub registry: String,
}

impl Zot {
    pub async fn start() -> TestResult<Self> {
        Self::start_within(START_LIMIT).await
    }

    pub async fn start_within(limit: Duration) -> TestResult<Self> {
        let image = match std::env::consts::ARCH {
            "x86_64" => "ghcr.io/project-zot/zot-linux-amd64",
            "aarch64" => "ghcr.io/project-zot/zot-linux-arm64",
            arch => return Err(format!("no Zot fixture configured for {arch}").into()),
        };
        // A container that an abandoned start still creates carries the lifeline's label, so a later test process
        // removes it.
        let container = tokio::select! {
            started = start_tied(|| GenericImage::new(image, "latest").with_exposed_port(REGISTRY_PORT.tcp()).into()) => {
                started.map_err(|error| ContainerFixtureError::new(format_args!("the Zot registry did not start: {error}")))?
            }
            () = tokio::time::sleep(limit) => {
                return Err(ContainerFixtureError::new(format_args!(
                    "the Zot registry did not start within {limit:?}: the container engine is still pulling, creating or \
                     starting {image}"
                ))
                .into());
            }
        };
        let port = published_port(&container, REGISTRY_PORT).await;
        wait_ready(port).await?;
        Ok(Self {
            _container: container,
            registry: format!("127.0.0.1:{port}"),
        })
    }

    pub fn host(&self) -> TestResult<RegistryHost> {
        Ok(RegistryHost::new(self.registry.clone())?)
    }

    pub fn oci_client(&self) -> TestResult<OciClient> {
        Ok(OciClient::new(OciClientConfig {
            insecure_registries: vec![self.host()?],
            ..Default::default()
        })?)
    }
}

async fn wait_ready(port: u16) -> Result<(), ContainerFixtureError> {
    let client = reqwest::Client::new();
    let ready = async {
        loop {
            if let Ok(response) = client.get(format!("http://127.0.0.1:{port}/v2/")).send().await
                && (response.status().is_success() || response.status().as_u16() == 401)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::time::timeout(READY_LIMIT, ready).await.map_err(|_| {
        ContainerFixtureError::new(format_args!(
            "zot did not become ready on port {port} within {READY_LIMIT:?}"
        ))
    })
}

pub fn sleeper_spec(name: &str, env: Vec<String>) -> ContainerRunSpec {
    ContainerRunSpec {
        name: format!("{name}-{}", fresh_id()),
        image: ALPINE_IMAGE.to_string(),
        memory_mib: 256,
        cpu: 1.0,
        disk_mib: None,
        env,
        binds: vec![],
        network_mode: "none".to_string(),
        entrypoint_override: None,
        cmd_override: Some(vec!["sleep".to_string(), "600".to_string()]),
        working_dir: None,
        user: None,
        cap_add: vec![],
        cap_drop: vec![],
        exposed_ports: vec![],
        hardening: Default::default(),
        labels: Default::default(),
    }
}

/// Exports a running alpine container's rootfs and pushes it as a snapshot artifact.
///
/// The source container writes a unique marker into its rootfs first, so every call
/// yields a different artifact digest: two tests restoring snapshots never share one
/// `trogon-sandbox-restore:restored-<digest>` image on the shared daemon, and a test that
/// removes its own image (#3651) cannot touch another's.
pub async fn push_test_snapshot(zot: &Zot, repository: &str) -> TestResult<OciArtifactRef> {
    let engine = Arc::new(crate::docker_support::engine().await?);
    let provider = LocalDockerProvider::new(
        Arc::clone(&engine) as Arc<dyn DockerEngine>,
        crate::docker_support::EGRESS_PROXY_IMAGE.to_string(),
    );
    // The Engine API never pulls on its own, and a fresh daemon starts without the image.
    engine.ensure_image(ALPINE_IMAGE).await?;
    let mut spec = sleeper_spec("snapshot-src", vec![]);
    spec.cmd_override = Some(vec![
        "sh".into(),
        "-c".into(),
        format!("echo {} > /snapshot-marker && exec sleep 600", fresh_id()),
    ]);
    let container_id = engine.create_and_start(spec).await?.container_id;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let exported = provider.commit_and_export_rootfs(&container_id).await;
    let _ = engine.kill(&container_id).await;
    let gz_tar = gzip_tar(&exported?)?;
    let (artifact_ref, _bytes) = push_rootfs_artifact(&zot.oci_client()?, &zot.registry, repository, gz_tar).await?;
    Ok(artifact_ref)
}

pub fn snapshot_lease_request(artifact_ref: &OciArtifactRef, tenant: &str) -> TestResult<LeaseRequest> {
    snapshot_lease_with_parent(artifact_ref, tenant, None)
}

pub fn snapshot_lease_with_parent(
    artifact_ref: &OciArtifactRef,
    tenant: &str,
    parent: Option<OciImageRef>,
) -> TestResult<LeaseRequest> {
    let spec = SandboxSpec::new(SandboxSpecParts {
        image: SandboxImage::Snapshot {
            reference: artifact_ref.clone(),
            parent,
        },
        workspace: WorkspaceSource::empty(),
        env: BTreeMap::new(),
        cpu_seconds: std::num::NonZeroU32::MIN,
        memory_mib: std::num::NonZeroU32::new(256).ok_or("memory")?,
        snapshot_out: None,
        network_policy: None,
        mounts: vec![],
        drives: vec![],
        exposed_ports: vec![],
        boot_mode: BootMode::Bare,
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

pub async fn build_registry_provider(zot: &Zot, warm_pool_config: WarmPoolConfig) -> TestResult<Rig> {
    let inner = crate::docker_support::local_provider(crate::docker_support::EGRESS_PROXY_IMAGE.to_string())
        .await?
        .with_owner(format!("zot-test-{}", fresh_id()));
    build_registry_provider_on_inner(zot, inner, warm_pool_config).await
}

/// Like [`build_registry_provider`], on a caller-built inner provider, for tests that
/// wrap the engine or its configuration.
pub async fn build_registry_provider_on_inner(
    zot: &Zot,
    inner: LocalDockerProvider,
    warm_pool_config: WarmPoolConfig,
) -> TestResult<Rig> {
    let server = JetStreamTestServer::start().await;
    let nats_url = server.address().to_string();
    let mut provider = DockerWorkerProvider::new(
        inner,
        ALPINE_IMAGE.to_string(),
        server.jetstream().await,
        nats_url,
        format!("zot-test-{}-worker", fresh_id()),
        adapter::build_oci_client(vec![zot.host()?])?,
        zot.registry.clone(),
        None,
        Arc::new(DigestCache::new(32)),
        VolumeRegion::new("us-east-1").ok(),
        None,
        warm_pool_config,
    )?;
    // Checkpoints these lanes capture travel encrypted. Older plaintext ones,
    // such as those pushed directly by a test, still restore.
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, key.as_mut_slice());
    provider.set_checkpoint_keys(CheckpointKeys::new(
        Some(CheckpointKey::from_bytes(key)),
        vec![],
        CheckpointPolicy::AllowPlaintext,
    )?);
    Ok(Rig {
        provider: Arc::new(provider),
        server,
    })
}

pub fn fresh_lease() -> LeaseId {
    crate::docker_support::fresh_lease_id()
}
