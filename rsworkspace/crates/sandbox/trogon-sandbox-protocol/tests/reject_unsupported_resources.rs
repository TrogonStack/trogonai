//! The guard that refuses a machine size outside the ranges a worker advertises.

mod provider_profile_fixture;

use serde_json::{Value, json};
use trogon_sandbox_contract::{CapabilitySupport, ProviderCapabilityProfile, ResourceRange, SandboxSpec};
use trogon_sandbox_protocol::{SizedResource, reject_unsupported_resources};

use provider_profile_fixture::mock_profile;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn spec(sizes: Value) -> Result<SandboxSpec, Box<dyn std::error::Error>> {
    let mut wire = json!({
        "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
        "workspace": { "empty": {} },
        "cpu_seconds": 10,
        "memory_mib": 512,
        "env": {},
        "boot_mode": "entrypoint_default",
    });
    for (field, value) in sizes.as_object().ok_or("sizes must be an object")? {
        wire[field] = value.clone();
    }
    Ok(serde_json::from_value(wire)?)
}

/// A profile that advertises no sized resource.
fn unsized_profile() -> ProviderCapabilityProfile {
    mock_profile(CapabilitySupport::Unsupported)
}

fn sized_profile() -> Result<ProviderCapabilityProfile, Box<dyn std::error::Error>> {
    let mut profile = unsized_profile();
    profile.resources.vcpu_millis = Some(ResourceRange::new(1000, 4000)?);
    profile.resources.memory_mib = Some(ResourceRange::new(256, 1024)?);
    profile.resources.disk_mib = Some(ResourceRange::new(64, 2048)?);
    Ok(profile)
}

fn refused(
    sizes: Value,
    profile: &ProviderCapabilityProfile,
) -> Result<(SizedResource, u32), Box<dyn std::error::Error>> {
    let error = reject_unsupported_resources(&spec(sizes)?, profile)
        .err()
        .ok_or("expected a refusal")?;
    Ok((error.resource(), error.requested()))
}

#[test]
fn an_unsized_spec_runs_on_a_worker_that_advertises_no_size() -> TestResult {
    reject_unsupported_resources(&spec(json!({}))?, &unsized_profile())?;
    Ok(())
}

#[test]
fn a_size_the_worker_does_not_advertise_is_refused() -> TestResult {
    let profile = unsized_profile();
    assert_eq!(
        refused(json!({ "vcpu_millis": 1000 }), &profile)?,
        (SizedResource::VcpuMillis, 1000)
    );
    assert_eq!(
        refused(json!({ "disk_mib": 1024 }), &profile)?,
        (SizedResource::DiskMib, 1024)
    );
    Ok(())
}

#[test]
fn a_size_outside_the_advertised_range_is_refused() -> TestResult {
    let profile = sized_profile()?;
    assert_eq!(
        refused(json!({ "vcpu_millis": 500 }), &profile)?,
        (SizedResource::VcpuMillis, 500)
    );
    assert_eq!(
        refused(json!({ "vcpu_millis": 4001 }), &profile)?,
        (SizedResource::VcpuMillis, 4001)
    );
    assert_eq!(
        refused(json!({ "disk_mib": 4096 }), &profile)?,
        (SizedResource::DiskMib, 4096)
    );
    assert_eq!(
        refused(json!({ "memory_mib": 2048 }), &profile)?,
        (SizedResource::MemoryMib, 2048)
    );
    Ok(())
}

#[test]
fn a_size_inside_every_advertised_range_runs() -> TestResult {
    let sizes = json!({ "vcpu_millis": 4000, "memory_mib": 256, "disk_mib": 64 });
    reject_unsupported_resources(&spec(sizes)?, &sized_profile()?)?;
    Ok(())
}

#[test]
fn memory_is_only_checked_against_an_advertised_memory_range() -> TestResult {
    reject_unsupported_resources(&spec(json!({ "memory_mib": 65_536 }))?, &unsized_profile())?;
    Ok(())
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the rendered message is the contract under test; typed fields are matched separately"
    )
)]
fn the_refusal_names_the_field_and_the_advertised_range() -> TestResult {
    let error = reject_unsupported_resources(&spec(json!({ "vcpu_millis": 500 }))?, &sized_profile()?)
        .err()
        .ok_or("expected a refusal")?;
    assert_eq!(error.advertised(), Some(ResourceRange::new(1000, 4000)?));
    assert_eq!(
        error.to_string(),
        "vcpu_millis = 500 is outside what this worker advertises (1000..=4000)"
    );
    let error = reject_unsupported_resources(&spec(json!({ "disk_mib": 64 }))?, &unsized_profile())
        .err()
        .ok_or("expected a refusal")?;
    assert_eq!(
        error.to_string(),
        "disk_mib = 64 is outside what this worker advertises (not advertised)"
    );
    Ok(())
}
