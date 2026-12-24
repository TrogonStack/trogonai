use super::*;
use serde_json::json;
use trogon_sandbox_contract::{GuestArchitecture, GuestOs, ImageKind};

#[test]
fn guest_modes_advertise_distinct_isolation_and_only_verified_wasm_cpu_enforcement() -> anyhow::Result<()> {
    for (mode, tier) in [
        (GuestExecutionMode::Native, IsolationTier::MicroVm),
        (GuestExecutionMode::Wasm, IsolationTier::WasmMicroVm),
        (GuestExecutionMode::Emulated, IsolationTier::EmulatedVm),
    ] {
        for cpu_time_limit in [false, true] {
            let guest = GuestRuntime {
                os: GuestOs::Darwin,
                architecture: GuestArchitecture::Arm64,
                execution_mode: mode,
                accelerator: None,
            };
            let boot = serde_json::from_value(json!({
                "image":{"registry":"","repository":"synthetic","digest":format!("sha256:{}", "a".repeat(64))},
                "max_cpus":1,"max_memory_mib":64,"disk_mib":4
            }))?;
            let beat = heartbeat(
                guest,
                boot,
                GuestFeatures {
                    cold_snapshots: true,
                    file_ops: true,
                    cpu_time_limit,
                    application_preview: true,
                },
                WorkerId::new("synthetic-worker")?,
                2,
                1,
            );
            assert_eq!(beat.profile.isolation.default_tier, tier);
            assert_eq!(beat.profile.isolation.supported_tiers, vec![tier]);
            assert_eq!(
                beat.profile.resources.enforces_cpu_time_limit,
                CapabilitySupport::from(cpu_time_limit && mode == GuestExecutionMode::Wasm)
            );
            assert_eq!(beat.capacity.current_leases, 1);
            assert_eq!(beat.profile.placement.image_kinds, [ImageKind::ProviderImage]);
            assert_eq!(
                beat.profile
                    .resources
                    .disk_mib
                    .as_ref()
                    .map(|range| (range.min(), range.max())),
                Some((4, 4))
            );
        }
    }
    Ok(())
}
