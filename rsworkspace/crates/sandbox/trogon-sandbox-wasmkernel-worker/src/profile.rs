use std::num::NonZeroU32;

use trogon_sandbox_contract::{
    CapabilitySupport, DormancyCapability, EgressCapability, EgressEnforcementLevel, GuestArchitecture,
    GuestExecutionMode, GuestOs, GuestRuntime, IngressCapability, IsolationCapability, IsolationTier,
    LifecycleCapability, PerformanceProfile, PlacementCapability, ProviderCapabilityProfile, ResourceCapability,
    ResourceLimitMechanism, ResourceRange, SnapshotCapability, VolumeCapability,
};

use crate::TemplateName;
use crate::constants::PROVIDER;

/// What a worker serves that gives each lease `cpus` virtual CPUs and `memory_mib` MiB, which hold its files too.
pub fn capability_profile(
    template: &TemplateName,
    cpus: u32,
    memory_mib: u32,
    max_leases: NonZeroU32,
) -> ProviderCapabilityProfile {
    let on = CapabilitySupport::Supported;
    let off = CapabilitySupport::Unsupported;
    let vcpu_millis = cpus.saturating_mul(1000);
    ProviderCapabilityProfile {
        provider: PROVIDER,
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
            default_tier: IsolationTier::EmulatedVm,
            supported_tiers: vec![IsolationTier::EmulatedVm],
            // The guest has no network to begin with, so there is no way out to guard.
            egress_enforcement: EgressEnforcementLevel::Mandatory,
            egress: EgressCapability::DENY_ONLY,
            supports_privileged: off,
            supports_sandbox_users: off,
            supports_interactive_stdin: off,
            supports_named_processes: off,
            supports_process_readiness: off,
            supports_graceful_stop: on,
            supports_command_restart: off,
            supports_command_cancellation: off,
            supports_command_launch_cancellation: off,
            supports_port_preview: off,
            supports_expose_after_create: off,
            supports_evidence_streaming: off,
            supports_output_streaming: on,
            supports_domain_allowlist: off,
            supports_tls_intercept: off,
            supports_secret_substitution: off,
            supports_secret_bindings: off,
            supports_masked_files: off,
            supports_fs_policy: off,
            supports_file_ops: on,
            supports_file_search: off,
            supports_file_archive: off,
            supports_output_redaction: on,
            supports_terminal: off,
            resource_limits: ResourceLimitMechanism::Runtime,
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
            max_lease_lifetime_seconds: None,
            dormancy: DormancyCapability::NONE,
        },
        performance: PerformanceProfile {
            cold_start_p50_ms: 0,
            cold_restore_p50_ms: 0,
            checkpoint_p50_us: None,
            reset_p50_us: None,
            max_concurrent_sandboxes: Some(max_leases.get()),
        },
        resources: ResourceCapability {
            vcpu_millis: ResourceRange::new(vcpu_millis, vcpu_millis).ok(),
            memory_mib: ResourceRange::new(memory_mib, memory_mib).ok(),
            ..ResourceCapability::default()
        },
        placement: PlacementCapability {
            template: Some(template.as_str().to_owned()),
            guest: Some(GuestRuntime {
                os: GuestOs::Linux,
                architecture: GuestArchitecture::Arm64,
                execution_mode: GuestExecutionMode::Emulated,
                accelerator: None,
            }),
            ..PlacementCapability::provider_image_only()
        },
        ingress: IngressCapability {
            max_exposed_ports: Some(0),
        },
    }
}

#[cfg(test)]
mod tests;
