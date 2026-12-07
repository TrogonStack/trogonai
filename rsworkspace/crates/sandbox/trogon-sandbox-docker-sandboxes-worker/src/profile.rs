use trogon_sandbox_contract::{
    CapabilitySupport, DormancyCapability, EgressCapability, EgressEnforcementLevel, IngressCapability,
    IsolationCapability, IsolationTier, LifecycleCapability, PerformanceProfile, PlacementCapability,
    ProviderCapabilityProfile, ProviderKind, ResourceCapability, ResourceLimitMechanism, ResourceRange,
    SnapshotCapability, VolumeCapability,
};

pub const DEFAULT_MAX_LEASES: u32 = 4;

pub(crate) const MAX_LEASE_TTL_SECONDS: u32 = 24 * 60 * 60;
pub(crate) const CLOUD_COMPUTE: [(u32, u32); 5] = [(1, 2048), (2, 4096), (4, 8192), (8, 16384), (16, 32768)];

pub fn capability_profile(max_leases: u32) -> ProviderCapabilityProfile {
    let off = CapabilitySupport::Unsupported;
    ProviderCapabilityProfile {
        provider: ProviderKind::DockerSandboxes,
        snapshot: SnapshotCapability {
            can_snapshot: off,
            can_checkpoint_running: off,
            can_restore: off,
            supported_artifact_types: Vec::new(),
            layered_deltas: off,
            max_snapshot_size_bytes: None,
            supports_native_snapshots: off,
            can_checkpoint: off,
            can_reset: off,
            supports_in_place_rollback: off,
        },
        volume: VolumeCapability {
            supported_modes: Vec::new(),
            supports_s3_backend: off,
            supports_fuse_mounts: off,
        },
        isolation: IsolationCapability {
            default_tier: IsolationTier::MicroVm,
            supported_tiers: vec![IsolationTier::MicroVm],
            egress_enforcement: EgressEnforcementLevel::None,
            supports_privileged: off,
            supports_sandbox_users: off,
            supports_interactive_stdin: off,
            supports_named_processes: off,
            supports_process_readiness: off,
            supports_graceful_stop: off,
            supports_command_restart: off,
            supports_command_cancellation: off,
            supports_command_launch_cancellation: off,
            supports_port_preview: off,
            supports_expose_after_create: off,
            supports_evidence_streaming: off,
            supports_output_streaming: off,
            supports_domain_allowlist: off,
            supports_tls_intercept: off,
            supports_secret_substitution: off,
            supports_secret_bindings: off,
            supports_masked_files: off,
            supports_fs_policy: off,
            supports_file_ops: off,
            supports_file_search: off,
            supports_file_archive: off,
            supports_output_redaction: off,
            supports_terminal: off,
            resource_limits: ResourceLimitMechanism::Runtime,
            egress: EgressCapability::NONE,
            supports_hardening_overrides: off,
            supports_change_tracking: off,
            supports_file_watch: off,
            supports_persistent_runtime: off,
            supports_dir_transfer: off,
            supports_browser: off,
            supports_network_policy_update: off,
            supports_sandbox_groups: off,
        },
        lifecycle: LifecycleCapability {
            supports_warm_pool: off,
            max_warm_pool_size: None,
            supports_named_tags: off,
            supports_prewarm_per_tenant: off,
            supports_pause_resume: off,
            supports_native_auto_stop: off,
            max_lease_lifetime_seconds: Some(MAX_LEASE_TTL_SECONDS),
            dormancy: DormancyCapability::default(),
        },
        performance: PerformanceProfile {
            cold_start_p50_ms: 0,
            cold_restore_p50_ms: 0,
            checkpoint_p50_us: None,
            reset_p50_us: None,
            max_concurrent_sandboxes: Some(max_leases),
        },
        resources: ResourceCapability {
            vcpu_millis: ResourceRange::new(1000, 16_000).ok(),
            ..ResourceCapability::default()
        },
        placement: PlacementCapability::default(),
        ingress: IngressCapability {
            max_exposed_ports: Some(0),
        },
    }
}
