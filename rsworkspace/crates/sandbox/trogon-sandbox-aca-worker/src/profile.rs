use std::sync::LazyLock;

use trogon_sandbox_contract::{
    CapabilitySupport::{Supported, Unsupported},
    DormancyCapability, EgressCapability, EgressEnforcementLevel, GuestArchitecture, GuestRuntime, IngressCapability,
    IsolationCapability, IsolationTier, LifecycleCapability, PerformanceProfile, PlacementCapability,
    ProviderCapabilityProfile, ProviderKind, ResourceLimitMechanism, SnapshotCapability, VolumeCapability, VolumeMode,
};

/// What this worker can and cannot do, as advertised in its heartbeat.
///
/// Dynamic Sessions exposes only an HTTP data plane: no snapshots, no volume or mount primitive,
/// no egress policy and no published ports. Volumes reach a session by being uploaded into it as
/// files, so FUSE mounts are not offered.
pub static PROFILE: LazyLock<ProviderCapabilityProfile> = LazyLock::new(|| ProviderCapabilityProfile {
    provider: ProviderKind::AzureContainerApps,
    snapshot: SnapshotCapability {
        can_snapshot: Unsupported,
        can_checkpoint_running: Unsupported,
        can_restore: Unsupported,
        supported_artifact_types: Vec::new(),
        layered_deltas: Unsupported,
        supports_native_snapshots: Unsupported,
        can_checkpoint: Unsupported,
        can_reset: Unsupported,
        supports_in_place_rollback: Unsupported,
        max_snapshot_size_bytes: None,
    },
    volume: VolumeCapability {
        supported_modes: vec![VolumeMode::ReadOnly, VolumeMode::ReadWrite],
        supports_s3_backend: Supported,
        supports_fuse_mounts: Unsupported,
    },
    isolation: IsolationCapability {
        default_tier: IsolationTier::MicroVm,
        supported_tiers: vec![IsolationTier::MicroVm],
        egress_enforcement: EgressEnforcementLevel::None,
        supports_privileged: Unsupported,
        supports_sandbox_users: Unsupported,
        supports_interactive_stdin: Unsupported,
        supports_named_processes: Unsupported,
        supports_process_readiness: Unsupported,
        supports_graceful_stop: Unsupported,
        supports_command_restart: Unsupported,
        supports_command_cancellation: Unsupported,
        supports_command_launch_cancellation: Unsupported,
        supports_port_preview: Unsupported,
        supports_expose_after_create: Unsupported,
        supports_evidence_streaming: Supported,
        supports_output_streaming: Unsupported,
        supports_domain_allowlist: Unsupported,
        supports_tls_intercept: Unsupported,
        supports_secret_substitution: Unsupported,
        supports_secret_bindings: Unsupported,
        supports_masked_files: Unsupported,
        supports_fs_policy: Unsupported,
        supports_file_ops: Unsupported,
        supports_file_search: Unsupported,
        supports_file_archive: Unsupported,
        supports_output_redaction: Unsupported,
        supports_terminal: Unsupported,
        resource_limits: ResourceLimitMechanism::None,
        egress: EgressCapability::NONE,
        supports_hardening_overrides: Unsupported,
        supports_change_tracking: Unsupported,
        supports_file_watch: Unsupported,
        supports_persistent_runtime: Unsupported,
        supports_dir_transfer: Unsupported,
        supports_browser: Unsupported,
        supports_network_policy_update: Unsupported,
        supports_sandbox_groups: Unsupported,
    },
    lifecycle: LifecycleCapability {
        supports_warm_pool: Unsupported,
        max_warm_pool_size: None,
        supports_named_tags: Unsupported,
        supports_prewarm_per_tenant: Unsupported,
        supports_pause_resume: Unsupported,
        supports_native_auto_stop: Unsupported,
        max_lease_lifetime_seconds: None,
        dormancy: DormancyCapability::NONE,
    },
    performance: PerformanceProfile {
        cold_start_p50_ms: 3000,
        cold_restore_p50_ms: 8000,
        checkpoint_p50_us: None,
        reset_p50_us: None,
        max_concurrent_sandboxes: Some(4),
    },
    resources: Default::default(),
    // "Linux-based (linux/amd64) container images are required":
    // https://learn.microsoft.com/en-us/azure/container-apps/containers
    placement: PlacementCapability {
        guest: Some(GuestRuntime::native_linux(GuestArchitecture::Amd64)),
        ..PlacementCapability::container_only()
    },
    ingress: IngressCapability {
        max_exposed_ports: Some(0),
    },
    device: Default::default(),
});
