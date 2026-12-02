use std::sync::LazyLock;

use trogon_sandbox_contract::{
    CapabilitySupport::{Supported, Unsupported},
    DormancyCapability, EgressCapability, EgressEnforcementLevel, IsolationCapability, IsolationTier,
    LifecycleCapability, PerformanceProfile, ProviderCapabilityProfile, ProviderKind, ResourceLimitMechanism,
    SnapshotCapability, VolumeCapability,
};

/// What this worker can and cannot do, as advertised in its heartbeat.
pub static PROFILE: LazyLock<ProviderCapabilityProfile> = LazyLock::new(|| ProviderCapabilityProfile {
    provider: ProviderKind::Wasmcloud,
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
        supported_modes: Vec::new(),
        supports_s3_backend: Unsupported,
        supports_fuse_mounts: Unsupported,
    },
    isolation: IsolationCapability {
        // The guest is a component run by wasmtime on the host, the same kind of sandbox as the
        // V8/Wasm worker's, so this is the tier that describes it. It is deliberately not
        // advertised for placement: `IsolationTier::providers_supporting` does not list this
        // provider, so a lease asking for a tier is never placed here, and a lease names the
        // provider explicitly.
        default_tier: IsolationTier::WasmMicroVm,
        supported_tiers: vec![IsolationTier::WasmMicroVm],
        // Reported as best effort, not mandatory: the workload is rendered with no allowed hosts,
        // but nothing here proves a guest connect is refused. Raise it only with a case that does.
        egress_enforcement: EgressEnforcementLevel::BestEffort,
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
        resource_limits: ResourceLimitMechanism::Runtime,
        egress: EgressCapability::DENY_ONLY,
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
        cold_start_p50_ms: 1500,
        cold_restore_p50_ms: 0,
        checkpoint_p50_us: None,
        reset_p50_us: None,
        max_concurrent_sandboxes: None,
    },
    resources: Default::default(),
    placement: Default::default(),
    ingress: Default::default(),
});

#[cfg(test)]
mod tests {
    #[test]
    fn the_profile_advertises_no_volume_modes() {
        assert!(super::PROFILE.volume.supported_modes.is_empty());
    }
}
