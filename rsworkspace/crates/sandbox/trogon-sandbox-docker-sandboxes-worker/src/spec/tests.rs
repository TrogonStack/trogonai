use anyhow::Result;
use serde_json::{Value, json};
use trogon_sandbox_contract::{
    BootMode, CapabilityRequirements, GuestArchitecture, GuestRuntime, IsolationTier, LeaseRequest,
};
use trogon_sandbox_protocol::SizedResource;

use crate::{ProviderError, capability_profile};

use super::prepare_create;

fn lease_request(boot_mode: BootMode, env: Value) -> Result<LeaseRequest> {
    Ok(serde_json::from_value(json!({
        "tenant": "fixture",
        "provider_pref": ["docker_sandboxes"],
        "spec": {
            "image": {
                "kind": "registry",
                "reference": {"registry": "docker.io", "repository": "library/alpine", "tag": "3.22"},
            },
            "workspace": {"empty": {}},
            "cpu_seconds": 10,
            "memory_mib": 2048,
            "boot_mode": boot_mode,
            "env": env,
        },
        "ttl_seconds": 60,
        "idempotency_key": "fixture",
        "isolation_tier": "micro_vm",
    }))?)
}

#[test]
fn entrypoint_boot_rejects_an_environment_it_cannot_deliver() -> Result<()> {
    let request = lease_request(BootMode::EntrypointDefault, json!({"APP_MODE": "worker"}))?;
    assert!(matches!(
        prepare_create(&request, &capability_profile(1)),
        Err(ProviderError::Unsupported(_))
    ));
    Ok(())
}

#[test]
fn bare_boot_keeps_lease_environment_out_of_create_metadata() -> Result<()> {
    let request = lease_request(BootMode::Bare, json!({"APP_MODE": "worker"}))?;
    assert!(prepare_create(&request, &capability_profile(1))?.environment.is_empty());
    Ok(())
}

#[test]
fn minimum_isolation_uses_the_broker_order_and_exact_isolation_still_matches() -> Result<()> {
    let mut request = lease_request(BootMode::EntrypointDefault, json!({}))?;
    for min in [
        IsolationTier::Container,
        IsolationTier::Bwrap,
        IsolationTier::UserSpaceKernel,
        IsolationTier::MicroVm,
    ] {
        request.required_capabilities = Some(CapabilityRequirements {
            min_isolation_tier: Some(min),
            ..CapabilityRequirements::default()
        });
        assert!(
            prepare_create(&request, &capability_profile(1)).is_ok(),
            "minimum tier {min:?}"
        );
    }

    request.required_capabilities = Some(CapabilityRequirements {
        min_isolation_tier: Some(IsolationTier::FullVm),
        ..CapabilityRequirements::default()
    });
    assert!(matches!(
        prepare_create(&request, &capability_profile(1)),
        Err(ProviderError::Unsupported(_))
    ));

    request.isolation_tier = Some(IsolationTier::Container);
    request.required_capabilities = None;
    assert!(matches!(
        prepare_create(&request, &capability_profile(1)),
        Err(ProviderError::Unsupported(_))
    ));
    Ok(())
}

#[test]
fn sizes_and_privilege_the_profile_does_not_advertise_are_refused_by_the_shared_checks() -> Result<()> {
    let profile = capability_profile(1);
    for (field, value, resource) in [
        ("vcpu_millis", json!(32_000), SizedResource::VcpuMillis),
        ("disk_mib", json!(2048), SizedResource::DiskMib),
    ] {
        let mut request = lease_request(BootMode::EntrypointDefault, json!({}))?;
        let mut wire = serde_json::to_value(&request)?;
        wire["spec"][field] = value;
        request = serde_json::from_value(wire)?;
        assert!(
            matches!(prepare_create(&request, &profile), Err(ProviderError::ResourceUnsupported(refusal)) if refusal.resource() == resource),
            "{field}"
        );
    }
    let mut wire = serde_json::to_value(lease_request(BootMode::EntrypointDefault, json!({}))?)?;
    wire["spec"]["privileged"] = json!(true);
    let request: LeaseRequest = serde_json::from_value(wire)?;
    assert!(matches!(
        prepare_create(&request, &profile),
        Err(ProviderError::PrivilegedUnsupported(_))
    ));
    Ok(())
}

#[test]
fn a_request_below_one_core_is_rounded_up_to_the_smallest_compute() -> Result<()> {
    let mut wire = serde_json::to_value(lease_request(BootMode::EntrypointDefault, json!({}))?)?;
    wire["spec"]["vcpu_millis"] = json!(500);
    wire["spec"]["memory_mib"] = json!(512);
    let request: LeaseRequest = serde_json::from_value(wire)?;
    assert_eq!(prepare_create(&request, &capability_profile(1))?.cpus, 1);
    Ok(())
}

#[test]
fn a_lease_gets_only_the_configured_guest_platform() -> Result<()> {
    let lease = |platform: Value| -> Result<LeaseRequest> {
        let mut wire = serde_json::to_value(lease_request(BootMode::EntrypointDefault, json!({}))?)?;
        wire["spec"]["platform"] = platform;
        Ok(serde_json::from_value(wire)?)
    };
    let amd64 = json!({"os": "linux", "architecture": "amd64"});
    let unset = capability_profile(1);
    let mut configured = capability_profile(1);
    configured.placement.guest = Some(GuestRuntime::native_linux(GuestArchitecture::Amd64));

    let unnamed = lease_request(BootMode::EntrypointDefault, json!({}))?;
    assert_eq!(prepare_create(&unnamed, &unset)?.guest_architecture, None);
    for request in [unnamed, lease(json!({"guest": amd64}))?] {
        let create = prepare_create(&request, &configured)?;
        assert_eq!(create.guest_architecture, Some(GuestArchitecture::Amd64));
    }

    for (platform, profile) in [
        (json!({"guest": amd64}), &unset),
        (json!({"guest": {"os": "linux", "architecture": "arm64"}}), &configured),
    ] {
        let refused = prepare_create(&lease(platform.clone())?, profile);
        assert!(matches!(refused, Err(ProviderError::GuestUnsupported(_))), "{platform}");
    }
    let options = lease(json!({"guest": amd64, "git_safe_directories": ["/workspace"]}))?;
    assert!(matches!(
        prepare_create(&options, &configured),
        Err(ProviderError::Unsupported(_))
    ));
    Ok(())
}
