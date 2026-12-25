//! The guard that refuses vault binding leases on workers that cannot have a proxy substitute the secret.

mod provider_profile_fixture;

use serde_json::json;
use trogon_sandbox_contract::{CapabilitySupport, ProviderKind, SandboxSpec};
use trogon_sandbox_protocol::{ProviderError, reject_unsupported_vault_binding};

use provider_profile_fixture::mock_profile;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn spec(bound: bool) -> Result<SandboxSpec, Box<dyn std::error::Error>> {
    Ok(serde_json::from_value(json!({
        "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
        "workspace": { "empty": {} },
        "cpu_seconds": 10,
        "memory_mib": 512,
        "vault_binding": bound.then(|| json!({"session_id":"session","inject_hosts":["api.example.com"]})),
        "network_policy": {"user_defined":{"rules":[{"domain":"api.example.com"}],"allow_ranges":[],"deny_ranges":[]}},
        "privileged": false,
        "boot_mode": "entrypoint_default",
    }))?)
}

fn profile(substitution: CapabilitySupport) -> trogon_sandbox_contract::ProviderCapabilityProfile {
    let mut profile = mock_profile(CapabilitySupport::Unsupported);
    profile.isolation.supports_secret_substitution = substitution;
    profile
}

#[test]
fn a_vault_lease_is_refused_when_the_profile_has_no_secret_substitution() -> TestResult {
    let error = reject_unsupported_vault_binding(&spec(true)?, &profile(CapabilitySupport::Unsupported))
        .err()
        .ok_or("expected a refusal")?;
    assert_eq!(error.provider(), ProviderKind::Mock);
    assert!(matches!(
        ProviderError::from(error),
        ProviderError::VaultBindingUnsupported(_)
    ));
    Ok(())
}

#[test]
fn a_vault_lease_is_allowed_when_the_profile_substitutes_secrets() -> TestResult {
    reject_unsupported_vault_binding(&spec(true)?, &profile(CapabilitySupport::Supported))?;
    Ok(())
}

#[test]
fn an_unbound_lease_is_allowed_on_any_profile() -> TestResult {
    reject_unsupported_vault_binding(&spec(false)?, &profile(CapabilitySupport::Unsupported))?;
    Ok(())
}
