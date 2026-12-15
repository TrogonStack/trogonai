//! Shared fixtures for the worker unit tests.

use std::collections::BTreeMap;
use std::error::Error;
use std::num::NonZeroU32;

use trogon_sandbox_contract::{
    LeasePersistence, LeasePrewarm, LeaseRequest, LeaseRequestKey, OciImageRef, ProviderKind, SandboxImage,
    SandboxSpec, SandboxSpecParts, SandboxTags, TenantId, WorkspaceSource,
};

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

/// The fields of a spec for a plain registry image, for a test to change before it builds the spec.
pub(crate) fn spec_parts() -> Result<SandboxSpecParts, Box<dyn Error>> {
    Ok(SandboxSpecParts {
        image: SandboxImage::Registry {
            reference: OciImageRef::parse_unqualified("alpine:3.20"),
            pull_secret: None,
        },
        workspace: WorkspaceSource::empty(),
        env: BTreeMap::new(),
        cpu_seconds: NonZeroU32::new(60).ok_or("cpu seconds")?,
        memory_mib: NonZeroU32::new(512).ok_or("memory")?,
        snapshot_out: None,
        network_policy: None,
        mounts: Vec::new(),
        drives: Vec::new(),
        exposed_ports: Vec::new(),
        boot_mode: Default::default(),
        working_dir: None,
        user: None,
        privileged: Default::default(),
        wasi_capabilities: None,
        fs_policy: None,
        secret_bindings: Default::default(),
        platform: Default::default(),
        idle_timeout_seconds: None,
        no_ttl: Default::default(),
        idle_policy: None,
        vcpu_millis: None,
        disk_mib: None,
        retention: Default::default(),
    })
}

pub(crate) fn spec() -> Result<SandboxSpec, Box<dyn Error>> {
    Ok(SandboxSpec::new(spec_parts()?)?)
}

/// A request for tenant `acme` with the given idempotency key.
pub(crate) fn lease_request(key: &str) -> Result<LeaseRequest, Box<dyn Error>> {
    lease_request_with(key, spec()?)
}

pub(crate) fn lease_request_with(key: &str, spec: SandboxSpec) -> Result<LeaseRequest, Box<dyn Error>> {
    Ok(LeaseRequest {
        tenant: TenantId::new("acme")?,
        provider_pref: vec![ProviderKind::LocalDocker],
        spec,
        ttl_seconds: 600,
        idempotency_key: LeaseRequestKey::new(key)?,
        isolation_tier: None,
        host_imports: Vec::new(),
        required_capabilities: None,
        prewarm: LeasePrewarm::Regular,
        tags: SandboxTags::default(),
        name: None,
        persistent: LeasePersistence::Persistent,
        native: None,
        region: None,
        fallback_regions: Vec::new(),
        operation_id: None,
    })
}

/// Whether this daemon accepts a CPU limit, which the worker asks for on every container it creates. Prints `skipped:`
/// and returns `false` when the daemon refuses one for lack of CPU CFS support; any other failure is an error. The
/// integration tests have the same probe in `tests/cpu_limit_support`.
///
/// The daemon validates the limit before it looks up the image, so the probe names an image that does not exist: it
/// pulls nothing and creates nothing, and "no such image" means the limit was accepted.
pub(crate) async fn engine_enforces_cpu_limit() -> anyhow::Result<bool> {
    use bollard::models::{ContainerCreateBody, HostConfig};
    use bollard::query_parameters::CreateContainerOptions;
    use trogon_sandbox_providers::BollardEngine;

    static PROBE: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    PROBE
        .get_or_try_init(|| async {
            let body = ContainerCreateBody {
                image: Some("cpu-limit-probe.invalid/absent:none".to_string()),
                host_config: Some(HostConfig {
                    nano_cpus: Some(1_000_000_000),
                    ..Default::default()
                }),
                ..Default::default()
            };
            match BollardEngine::connect()?
                .client()
                .create_container(None::<CreateContainerOptions>, body)
                .await
            {
                Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => Ok(true),
                Err(bollard::errors::Error::DockerResponseServerError { message, .. })
                    if message.contains("NanoCPUs") =>
                {
                    eprintln!(
                        "skipped: this daemon cannot set a CPU limit (no CPU CFS scheduler or cgroup cpu controller)"
                    );
                    Ok(false)
                }
                Err(error) => Err(error.into()),
                Ok(created) => anyhow::bail!("the CPU limit probe created container {}", created.id),
            }
        })
        .await
        .copied()
}
