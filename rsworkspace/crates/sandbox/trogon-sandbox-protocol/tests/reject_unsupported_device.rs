//! The guard that refuses device specs before a worker can provision them.

mod provider_profile_fixture;

use serde_json::json;
use trogon_sandbox_contract::{
    CapabilitySupport, DeviceCapability, DeviceModel, DevicePlatform, DevicePlatformCapability, DeviceRuntime,
    ProviderKind, SandboxSpec,
};
use trogon_sandbox_protocol::reject_unsupported_device;

use provider_profile_fixture::mock_profile;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn spec(with_device: bool) -> Result<SandboxSpec, Box<dyn std::error::Error>> {
    let mut value = json!({
        "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
        "workspace": { "empty": {} },
        "cpu_seconds": 10,
        "memory_mib": 512,
        "env": {},
        "privileged": false,
        "boot_mode": "entrypoint_default",
    });
    if with_device {
        value["device"] = json!({
            "platform": "ios",
            "runtime": "simulator",
            "model": "iphone_15",
        });
    }
    Ok(serde_json::from_value(value)?)
}

#[test]
fn rejects_device_and_names_the_provider() -> TestResult {
    let error = reject_unsupported_device(&spec(true)?, &mock_profile(Default::default()))
        .err()
        .ok_or("expected a rejection")?;
    assert_eq!(error.provider(), ProviderKind::Mock);
    Ok(())
}

#[test]
fn allows_specs_without_a_device() -> TestResult {
    reject_unsupported_device(&spec(false)?, &mock_profile(Default::default()))?;
    Ok(())
}

#[test]
fn allows_a_device_for_a_supported_profile() -> TestResult {
    let mut profile = mock_profile(Default::default());
    profile.device = DeviceCapability::new(
        vec![DevicePlatformCapability::new(
            DevicePlatform::Ios,
            vec![DeviceRuntime::new("18.0")?],
            vec![DeviceModel::new("iPhone")?],
        )?],
        CapabilitySupport::Supported,
        CapabilitySupport::Supported,
        CapabilitySupport::Unsupported,
        1,
    )?;

    reject_unsupported_device(&spec(true)?, &profile)?;
    Ok(())
}
