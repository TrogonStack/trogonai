//! Production sandbox-broker create ledger as the external tool effect.
//! Uses the broker's durable `operation_id` path over a local Mock backend and
//! JetStream operations, active leases, idempotency and quota buckets.

use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use async_nats::jetstream;
use async_trait::async_trait;
use bytes::Bytes;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_broker::{
    active_lease::NatsKvActiveLeaseStore,
    bus::BrokerBus,
    core::{BrokerConfig, BrokerCore, InMemoryDriveStore},
    digest_pinning::InMemorySnapshotPinStore,
    host_import_policy::InMemoryHostImportPolicy,
    host_mount_policy::InMemoryHostMountAllowList,
    idempotency::NatsKvIdempotencyStore,
    image_policy::InMemoryImageAllowList,
    limits::InMemoryTenantLimits,
    metrics::BrokerMetrics,
    named_lease::InMemoryNamedLeaseStore,
    operations::{NatsKvOperationStore, Operations},
    quota::{NatsKvQuotaStore, QuotaLimits},
    resolved_digest::InMemoryResolvedDigestStore,
    snapshot_tag::{InMemorySnapshotTagAuditor, InMemorySnapshotTagStore},
    worker_registry::InMemoryWorkerRegistry,
};
use trogon_sandbox_contract::{
    LeaseId, LeasePersistence, LeasePrewarm, LeaseRequest, LeaseRequestKey, LeaseResponse, OciImageRef, OperationId,
    ProviderDispatchPayload, ProviderKind, ProviderLease, SandboxId, SandboxImage, SandboxSpec, SandboxSpecParts,
    SandboxTags, TenantId, WorkspaceSource,
};

use super::EFFECT_TENANT;

#[tokio::test]
async fn argument_bound_create_replays_after_restart_and_rejects_changed_args() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let js = jetstream::new(server.client().await);
    // Same shape as an ACP peer message_id (UUID simple) plus the tool action.
    let message_id = "aabbccddeeff00112233445566778899";
    let lease = begin(&js, message_id).await?;
    retry(&js, message_id, &lease).await
}

/// JetStream KV bucket for the broker create ledger in Team loopback tests.
const OPERATIONS_BUCKET: &str = "TEAM_SANDBOX_CREATE_OPS";

/// Counts Mock dispatches so a replay can prove no second create.
#[derive(Default)]
struct LaunchBus(AtomicU32);

#[async_trait]
impl BrokerBus for LaunchBus {
    async fn request(&self, _subject: &str, payload: Bytes) -> anyhow::Result<Bytes> {
        if let Ok(cleanup) = serde_json::from_slice::<trogon_sandbox_contract::ProviderCleanupRequest>(&payload) {
            let response = trogon_sandbox_contract::ProviderCleanupResponse::Cleaned {
                identity: cleanup.identity,
                intent: cleanup.intent,
            };
            return Ok(serde_json::to_vec(&response)?.into());
        }
        let dispatch: ProviderDispatchPayload = serde_json::from_slice(&payload)?;
        self.0.fetch_add(1, Ordering::SeqCst);
        let key = match &dispatch.target {
            Some(target) => target.attempt_id.to_string(),
            None => dispatch.lease_id.as_str().to_string(),
        };
        let lease = ProviderLease {
            epoch: None,
            sandbox_id: SandboxId::new(format!("sandbox-{key}"))?,
            evidence_subject: "sandbox.evidence.team-loopback.>".into(),
            worker_id: dispatch.target.as_ref().map(|target| target.worker_id.clone()),
            attempt_id: dispatch.target.as_ref().map(|target| target.attempt_id.clone()),
        };
        Ok(Bytes::from(serde_json::to_vec(&lease)?))
    }

    async fn publish(&self, _subject: &str, _payload: Bytes) -> anyhow::Result<()> {
        Ok(())
    }
}

/// The test carries this lease ID across the crash solely for comparison.
/// Each prompt derives its operation ID independently from ACP metadata.
pub(super) async fn begin(js: &jetstream::Context, message_id: &str) -> Result<LeaseId> {
    let bus = Arc::new(LaunchBus::default());
    let core = durable_core(js, bus.clone(), "first").await?;
    let request = create_request(&operation_id(message_id)?, 300)?;
    let LeaseResponse::Granted(grant) = core.handle_lease_request(request).await else {
        return Err(anyhow!("expected a new lease before worker loss"));
    };
    ensure!(grant.created.is_created(), "first create must allocate a lease");
    assert_eq!(bus.0.load(Ordering::SeqCst), 1);
    Ok(grant.lease_id)
}

pub(super) async fn retry(js: &jetstream::Context, message_id: &str, expected: &LeaseId) -> Result<()> {
    let bus = Arc::new(LaunchBus::default());
    let core = durable_core(js, bus.clone(), "replacement").await?;
    let id = operation_id(message_id)?;
    let changed = create_request(&id, 120)?;
    assert!(matches!(
        core.handle_lease_request(changed).await,
        LeaseResponse::Denied(trogon_sandbox_contract::LeaseError::OperationConflict { .. })
    ));
    let request = create_request(&id, 300)?;
    let LeaseResponse::Granted(grant) = core.handle_lease_request(request).await else {
        return Err(anyhow!("expected the original lease on replay"));
    };
    assert_eq!(&grant.lease_id, expected);
    assert!(!grant.created.is_created());
    assert_eq!(bus.0.load(Ordering::SeqCst), 0, "a retry dispatched a second create");
    Ok(())
}

fn operation_id(message_id: &str) -> Result<OperationId> {
    ensure!(!message_id.is_empty(), "missing peer message identity");
    Ok(OperationId::new(format!(
        "{EFFECT_TENANT}-sandbox-create-{message_id}"
    ))?)
}

fn create_request(operation_id: &OperationId, ttl_seconds: u32) -> Result<LeaseRequest> {
    Ok(LeaseRequest {
        operation_id: Some(operation_id.clone()),
        tenant: TenantId::new(EFFECT_TENANT)?,
        provider_pref: vec![ProviderKind::Mock],
        spec: SandboxSpec::new(SandboxSpecParts {
            image: SandboxImage::Registry {
                reference: OciImageRef::parse_unqualified("ubuntu:24.04"),
                pull_secret: None,
            },
            workspace: WorkspaceSource::empty(),
            env: Default::default(),
            cpu_seconds: NonZeroU32::new(60).context("cpu seconds")?,
            memory_mib: NonZeroU32::new(512).context("memory")?,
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
            vault_binding: None,
            platform: Default::default(),
            idle_timeout_seconds: None,
            no_ttl: Default::default(),
            idle_policy: None,
            vcpu_millis: None,
            disk_mib: None,
            retention: Default::default(),
        })?,
        ttl_seconds,
        idempotency_key: LeaseRequestKey::new(format!("team-loopback-{}", operation_id.as_str()))?,
        isolation_tier: None,
        host_imports: vec![],
        required_capabilities: None,
        prewarm: LeasePrewarm::from(false),
        tags: SandboxTags::default(),
        name: None,
        persistent: LeasePersistence::from(true),
        native: None,
        region: None,
        fallback_regions: Vec::new(),
    })
}

async fn durable_core(js: &jetstream::Context, bus: Arc<LaunchBus>, owner: &str) -> Result<BrokerCore> {
    let store = Arc::new(NatsKvOperationStore::new(js.clone(), OPERATIONS_BUCKET, 1).await?);
    let active = Arc::new(NatsKvActiveLeaseStore::new(js.clone(), "TEAM_SANDBOX_LEASES").await?);
    let idempotency = Arc::new(NatsKvIdempotencyStore::new(js.clone(), "TEAM_SANDBOX_IDS").await?);
    let quota = Arc::new(NatsKvQuotaStore::new(js.clone(), "TEAM_SANDBOX_QUOTA").await?);
    let limits = QuotaLimits::built_in();
    Ok(BrokerCore::new(
        bus,
        quota,
        idempotency,
        active,
        Arc::new(InMemoryImageAllowList::new()),
        Arc::new(InMemoryHostMountAllowList::new()),
        Arc::new(InMemoryHostImportPolicy::new()),
        Arc::new(InMemoryTenantLimits::new()),
        InMemoryWorkerRegistry::with_always_available(Duration::from_secs(30)),
        InMemorySnapshotPinStore::new(),
        Arc::new(InMemorySnapshotTagStore::new(Arc::new(
            InMemorySnapshotTagAuditor::new(),
        ))),
        Arc::new(InMemoryResolvedDigestStore::new()),
        Arc::new(InMemoryDriveStore::new()),
        Arc::new(InMemoryNamedLeaseStore::new()),
        BrokerConfig {
            default_cpu_cap: limits.cpu,
            default_wall_cap: limits.wall,
            enforce_image_allowlist: false,
            enforce_worker_registry: false,
            default_max_cpu_per_request: 3600,
            default_max_memory_mib_per_request: 8192,
            default_active_lease_cap: limits.active,
            default_snapshot_caps: limits.snapshot,
            default_prewarm_count_cap: limits.prewarm_count,
            default_prewarm_cpu_cap: limits.prewarm_cpu,
            snapshot_registry: "snapshots.team-loopback".into(),
            provider_dispatch_timeout: Duration::from_secs(10),
            lease_acquire_wait: Duration::from_secs(10),
        },
        BrokerMetrics::new()?,
    )
    .with_operations(Arc::new(Operations::new(store, owner))))
}
