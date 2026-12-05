use trogon_sandbox_contract::{
    CapabilitySupport, DormancyCapability, EgressCapability, EgressEnforcementLevel, IngressCapability,
    IsolationCapability, IsolationTier, LifecycleCapability, PerformanceProfile, PlacementCapability,
    ProviderCapabilityProfile, ResourceCapability, ResourceLimitMechanism, ResourceRange, SnapshotCapability,
    VolumeCapability,
};

use crate::{CelestoSize, PROVIDER};

pub fn capability_profile(size: CelestoSize, template: &str, max_leases: u32) -> ProviderCapabilityProfile {
    let off = CapabilitySupport::Unsupported;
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
            supports_persistent_runtime: CapabilitySupport::Supported,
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
            supports_pause_resume: CapabilitySupport::Supported,
            supports_native_auto_stop: off,
            max_lease_lifetime_seconds: None,
            dormancy: DormancyCapability::SUSPEND_DISK,
        },
        performance: PerformanceProfile {
            cold_start_p50_ms: 0,
            cold_restore_p50_ms: 0,
            checkpoint_p50_us: None,
            reset_p50_us: None,
            max_concurrent_sandboxes: Some(max_leases),
        },
        resources: ResourceCapability {
            vcpu_millis: ResourceRange::new(size.vcpus() * 1000, size.vcpus() * 1000).ok(),
            memory_mib: ResourceRange::new(size.memory_mib(), size.memory_mib()).ok(),
            disk_mib: ResourceRange::new(size.disk_mib(), size.disk_mib()).ok(),
            ..ResourceCapability::default()
        },
        placement: PlacementCapability {
            template: Some(template.to_owned()),
            ..PlacementCapability::default()
        },
        ingress: IngressCapability {
            max_exposed_ports: Some(0),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_advertises_the_configured_memory_and_template() -> Result<(), Box<dyn std::error::Error>> {
        let profile = capability_profile(CelestoSize::Small, "scratch", 4);

        assert_eq!(profile.resources.memory_mib, Some(ResourceRange::new(3815, 3815)?));
        assert_eq!(profile.placement.template.as_deref(), Some("scratch"));
        Ok(())
    }
}
