use anyhow::Result;
use serde_json::{Value, json};
use trogon_sandbox_contract::{BootMode, CapabilityRequirements, IsolationTier, LeaseRequest};

use crate::ProviderError;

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
    assert!(matches!(prepare_create(&request), Err(ProviderError::Unsupported(_))));
    Ok(())
}

#[test]
fn bare_boot_keeps_lease_environment_out_of_create_metadata() -> Result<()> {
    let request = lease_request(BootMode::Bare, json!({"APP_MODE": "worker"}))?;
    assert!(prepare_create(&request)?.environment.is_empty());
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
        assert!(prepare_create(&request).is_ok(), "minimum tier {min:?}");
    }

    request.required_capabilities = Some(CapabilityRequirements {
        min_isolation_tier: Some(IsolationTier::FullVm),
        ..CapabilityRequirements::default()
    });
    assert!(matches!(prepare_create(&request), Err(ProviderError::Unsupported(_))));

    request.isolation_tier = Some(IsolationTier::Container);
    request.required_capabilities = None;
    assert!(matches!(prepare_create(&request), Err(ProviderError::Unsupported(_))));
    Ok(())
}
