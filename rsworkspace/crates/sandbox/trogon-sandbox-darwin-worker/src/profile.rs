use std::time::SystemTime;
use trogon_sandbox_contract::{
    CapabilitySupport, DormancyCapability, EgressCapability, EgressEnforcementLevel, GuestBootProfile,
    GuestExecutionMode, GuestRuntime, IngressCapability, IsolationCapability, IsolationTier, LifecycleCapability,
    PerformanceProfile, PlacementCapability, ProviderCapabilityProfile, ProviderKind, ResourceLimitMechanism,
    SnapshotCapability, VolumeCapability, WorkerCapabilities, WorkerCapacity, WorkerDispatchProtocol, WorkerHeartbeat,
    WorkerId,
};

pub struct GuestFeatures {
    pub cold_snapshots: bool,
    pub file_ops: bool,
    pub cpu_time_limit: bool,
    pub application_preview: bool,
}

pub fn heartbeat(
    guest: GuestRuntime,
    boot: GuestBootProfile,
    features: GuestFeatures,
    worker_id: WorkerId,
    limit: u16,
    available: usize,
) -> WorkerHeartbeat {
    let profile = profile(guest, boot, limit, features);
    WorkerHeartbeat {
        worker_id,
        provider: ProviderKind::DarwinVm,
        emitted_at: SystemTime::now(),
        dispatch_protocol: WorkerDispatchProtocol::TargetedV1,
        capacity: WorkerCapacity {
            max_concurrent_leases: u32::from(limit),
            current_leases: u32::from(limit).saturating_sub(u32::try_from(available).unwrap_or(u32::MAX)),
            capabilities: WorkerCapabilities::from(&profile),
        },
        profile,
        cached_digests: Vec::new(),
        warm_pool_population: Default::default(),
        native_volume_bindings: Vec::new(),
        supports_lease_epoch: CapabilitySupport::Supported,
    }
}

fn profile(
    guest: GuestRuntime,
    boot: GuestBootProfile,
    limit: u16,
    features: GuestFeatures,
) -> ProviderCapabilityProfile {
    let cold = features.cold_snapshots.into();
    let off = CapabilitySupport::Unsupported;
    let on = CapabilitySupport::Supported;
    let tier = match guest.execution_mode {
        GuestExecutionMode::Native => IsolationTier::MicroVm,
        GuestExecutionMode::Wasm => IsolationTier::WasmMicroVm,
        GuestExecutionMode::Emulated => IsolationTier::EmulatedVm,
    };
    let max_millis = boot.max_cpus.get().saturating_mul(1000);
    let disk_mib = boot
        .disk_mib
        .and_then(|size| trogon_sandbox_contract::ResourceRange::new(size.get(), size.get()).ok());
    ProviderCapabilityProfile {
        provider: ProviderKind::DarwinVm,
        isolation: IsolationCapability {
            default_tier: tier,
            supported_tiers: vec![tier],
            egress: EgressCapability::DENY_ONLY,
            egress_enforcement: EgressEnforcementLevel::Mandatory,
            resource_limits: ResourceLimitMechanism::Runtime,
            supports_interactive_stdin: on,
            supports_terminal: on,
            supports_output_streaming: on,
            supports_privileged: off,
            supports_sandbox_users: off,
            supports_named_processes: off,
            supports_process_readiness: off,
            supports_graceful_stop: off,
            supports_command_restart: off,
            supports_command_cancellation: off,
            supports_command_launch_cancellation: off,
            supports_port_preview: features.application_preview.into(),
            supports_expose_after_create: off,
            supports_evidence_streaming: off,
            supports_domain_allowlist: off,
            supports_tls_intercept: off,
            supports_secret_substitution: off,
            supports_secret_bindings: off,
            supports_masked_files: off,
            supports_fs_policy: off,
            supports_file_ops: features.file_ops.into(),
            supports_file_search: off,
            supports_file_archive: off,
            supports_output_redaction: off,
            supports_hardening_overrides: off,
            supports_change_tracking: off,
            supports_file_watch: off,
            supports_dir_transfer: off,
            supports_persistent_runtime: off,
            supports_browser: off,
            supports_network_policy_update: off,
            supports_sandbox_groups: off,
        },
        snapshot: SnapshotCapability {
            can_snapshot: off,
            can_checkpoint: off,
            can_reset: off,
            can_checkpoint_running: cold,
            can_restore: cold,
            supported_artifact_types: Vec::new(),
            layered_deltas: off,
            max_snapshot_size_bytes: None,
            supports_native_snapshots: cold,
            supports_in_place_rollback: off,
        },
        volume: VolumeCapability {
            supported_modes: Vec::new(),
            supports_s3_backend: off,
            supports_fuse_mounts: off,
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
            max_concurrent_sandboxes: Some(limit.into()),
        },
        placement: PlacementCapability {
            guest: Some(guest),
            guest_boot: Some(boot),
            ..PlacementCapability::provider_image_only()
        },
        ingress: IngressCapability {
            max_exposed_ports: Some(if features.application_preview {
                trogon_sandbox_darwin_runtime::MAX_APPLICATION_PORTS
            } else {
                0
            }),
        },
        device: Default::default(),
        resources: trogon_sandbox_contract::ResourceCapability {
            vcpu_millis: trogon_sandbox_contract::ResourceRange::new(1000, max_millis).ok(),
            disk_mib,
            enforces_cpu_time_limit: (features.cpu_time_limit && guest.execution_mode == GuestExecutionMode::Wasm)
                .into(),
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests;
