mod provider_profile_fixture;

use provider_profile_fixture::mock_profile;
use trogon_sandbox_contract::{
    CapabilityNeed, CapabilityRequirements, CapabilitySupport, DeviceCapability, DeviceModel, DevicePlatform,
    DevicePlatformCapability, DeviceRuntime,
};
use trogon_sandbox_protocol::ProfileSatisfies;

#[test]
fn device_requirement_is_refused_by_existing_profiles() {
    let profile = mock_profile(CapabilitySupport::Supported);
    let requirements = CapabilityRequirements {
        needs_device: CapabilityNeed::Required,
        ..CapabilityRequirements::default()
    };

    assert!(!profile.satisfies(&requirements));
}

#[test]
fn a_spec_without_device_requirement_is_unaffected() {
    let profile = mock_profile(CapabilitySupport::Supported);

    assert!(profile.satisfies(&CapabilityRequirements::default()));
}

#[test]
fn supported_device_capability_satisfies_the_requirement() -> Result<(), Box<dyn std::error::Error>> {
    let mut profile = mock_profile(CapabilitySupport::Supported);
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
    let requirements = CapabilityRequirements {
        needs_device: CapabilityNeed::Required,
        ..CapabilityRequirements::default()
    };

    assert!(profile.satisfies(&requirements));
    Ok(())
}
