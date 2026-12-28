use std::time::SystemTime;

use serde_json::{Value, json};

use super::ProviderOffering;
use crate::{
    EgressEnforcementLevel, ImageKind, IsolationTier, ProviderCapabilityProfile, ProviderKind, ProviderOfferingEntry,
    SandboxSpec, WorkerHeartbeat,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const ALL_PROVIDERS: [ProviderKind; 25] = [
    ProviderKind::K8sMicroVm,
    ProviderKind::Subprocess,
    ProviderKind::LocalDocker,
    ProviderKind::DockerSandboxes,
    ProviderKind::Daytona,
    ProviderKind::Modal,
    ProviderKind::Hyperlight,
    ProviderKind::V8Wasm,
    ProviderKind::DarwinVm,
    ProviderKind::KubeVirt,
    ProviderKind::AzureContainerApps,
    ProviderKind::Substrate,
    ProviderKind::Firecracker,
    ProviderKind::Proxmox,
    ProviderKind::Fly,
    ProviderKind::E2b,
    ProviderKind::Vercel,
    ProviderKind::Space,
    ProviderKind::Agent37,
    ProviderKind::Instabox,
    ProviderKind::Celesto,
    ProviderKind::Virtax,
    ProviderKind::Wasmcloud,
    ProviderKind::Wasmkernel,
    ProviderKind::Mock,
];

fn profile(overrides: Value) -> Result<ProviderCapabilityProfile, serde_json::Error> {
    let mut profile = json!({
        "provider": "firecracker",
        "snapshot": {
            "can_snapshot": true, "can_checkpoint_running": true, "can_restore": true,
            "supported_artifact_types": ["sandbox_rootfs_v1"], "layered_deltas": false
        },
        "volume": { "supported_modes": [], "supports_s3_backend": false },
        "isolation": {
            "default_tier": "micro_vm", "supported_tiers": ["micro_vm"], "egress_enforcement": "mandatory",
            "egress": { "deny_all": true }, "supports_file_ops": true, "supports_terminal": true,
            "supports_port_preview": true
        },
        "lifecycle": {
            "supports_warm_pool": false, "supports_named_tags": false,
            "supports_prewarm_per_tenant": false, "supports_pause_resume": true
        },
        "performance": { "cold_start_p50_ms": 0, "cold_restore_p50_ms": 0 },
        "placement": { "image_kinds": ["provider_image", "container"], "template": "guest:base" }
    });
    if let (Some(profile), Some(overrides)) = (profile.as_object_mut(), overrides.as_object()) {
        profile.extend(overrides.clone());
    }
    serde_json::from_value(profile)
}

#[test]
fn a_claim_holds_only_when_every_worker_makes_it() -> TestResult {
    let strong = profile(json!({}))?;
    let weak = profile(json!({
        "isolation": {
            "default_tier": "container", "supported_tiers": ["container"], "egress_enforcement": "best_effort"
        },
        "lifecycle": {
            "supports_warm_pool": false, "supports_named_tags": false,
            "supports_prewarm_per_tenant": false, "max_lease_lifetime_seconds": 60
        },
        "placement": { "image_kinds": ["container"], "template": "guest:other" }
    }))?;

    for workers in [[&strong, &weak], [&weak, &strong]] {
        let merged = ProviderOffering::merge(ProviderKind::Firecracker, workers).ok_or("no offering")?;
        assert_eq!(merged.isolation_tier, IsolationTier::Container);
        assert_eq!(merged.image.kinds, [ImageKind::Container]);
        assert_eq!(merged.image.default, None);
        assert!(!merged.network.deny_all);
        assert_eq!(merged.network.enforcement, EgressEnforcementLevel::BestEffort);
        assert_eq!(merged.limits.max_lifetime_seconds, Some(60));
        assert!(merged.actions.shell);
        assert!(!merged.actions.files);
        assert!(!merged.actions.terminal);
        assert!(!merged.actions.pause);
        assert!(merged.actions.snapshot);
        assert!(!merged.actions.expose_ports);
    }
    Ok(())
}

#[test]
fn a_listing_counts_and_merges_the_workers_of_each_provider() -> TestResult {
    let worker = |id: &str, kind: &str, terminal: bool| -> Result<WorkerHeartbeat, serde_json::Error> {
        let mut profile = profile(json!({}))?;
        profile.isolation.supports_terminal = terminal.into();
        serde_json::from_value(json!({
            "worker_id": id, "provider": kind,
            "capacity": { "max_concurrent_leases": 1, "current_leases": 0 },
            "emitted_at": SystemTime::UNIX_EPOCH, "profile": profile
        }))
    };
    let entries = ProviderOfferingEntry::from_live_workers(&[
        worker("a", "firecracker", true)?,
        worker("b", "firecracker", false)?,
        worker("c", "e2b", true)?,
    ]);

    let listed: Vec<_> = entries
        .iter()
        .map(|entry| (entry.provider, entry.live_workers, entry.offering.actions.terminal))
        .collect();
    assert_eq!(
        listed,
        [(ProviderKind::E2b, 1, true), (ProviderKind::Firecracker, 2, false)]
    );
    Ok(())
}

#[test]
fn a_create_spec_becomes_a_valid_sandbox_spec_for_every_provider() -> TestResult {
    for kind in ALL_PROVIDERS {
        let worker = profile(json!({
            "placement": { "template": "guest:base" },
            "resources": { "memory_mib": { "min": 1908, "max": 1908 } }
        }))?;
        let offering = ProviderOffering::merge(kind, [&worker]).ok_or("no offering")?;
        let create_spec = offering.create_spec.ok_or("no create_spec")?;
        assert_eq!(create_spec.memory_mib.get(), 1908);

        let mut request = serde_json::to_value(&create_spec)?;
        let fields = request.as_object_mut().ok_or("not an object")?;
        fields.insert("network_policy".to_owned(), json!("deny_all"));
        fields.insert("workspace".to_owned(), json!({ "empty": {} }));
        fields.insert("env".to_owned(), json!({}));
        let spec: SandboxSpec = serde_json::from_value(request)?;
        assert_eq!(spec.boot_mode(), kind.boot_mode());
    }
    Ok(())
}

#[test]
fn workers_that_need_different_values_offer_no_create_spec() -> TestResult {
    let small = profile(json!({ "resources": { "memory_mib": { "min": 256, "max": 256 } } }))?;
    let large = profile(json!({ "resources": { "memory_mib": { "min": 1024, "max": 1024 } } }))?;
    let merged = ProviderOffering::merge(ProviderKind::Celesto, [&small, &large]).ok_or("no offering")?;
    assert_eq!(merged.image.default.as_deref(), Some("guest:base"));
    assert_eq!(merged.create_spec, None);
    Ok(())
}

#[test]
fn a_shell_needs_a_worker_that_states_an_operating_system_image() -> TestResult {
    for placement in [json!({ "image_kinds": ["wasm_component"] }), json!({})] {
        let worker = profile(json!({ "placement": placement }))?;
        let offering = ProviderOffering::merge(ProviderKind::V8Wasm, [&worker]).ok_or("no offering")?;
        assert!(!offering.actions.shell);
    }
    Ok(())
}

#[test]
fn the_default_image_is_used_only_without_a_template() -> TestResult {
    for (placement, expected) in [
        (json!({ "default_image": "alpine:3.20" }), "alpine:3.20"),
        (
            json!({ "default_image": "alpine:3.20", "template": "guest:base" }),
            "guest:base",
        ),
    ] {
        let worker = profile(json!({ "placement": placement }))?;
        let offering = ProviderOffering::merge(ProviderKind::LocalDocker, [&worker]).ok_or("no offering")?;
        assert_eq!(offering.image.default.as_deref(), Some(expected));
    }
    Ok(())
}

#[test]
fn a_worker_that_publishes_no_ports_exposes_none() -> TestResult {
    let worker = profile(json!({ "ingress": { "max_exposed_ports": 0 } }))?;
    let offering = ProviderOffering::merge(ProviderKind::Firecracker, [&worker]).ok_or("no offering")?;
    assert!(!offering.actions.expose_ports);
    assert_eq!(ProviderOffering::merge(ProviderKind::Firecracker, []), None);
    Ok(())
}
