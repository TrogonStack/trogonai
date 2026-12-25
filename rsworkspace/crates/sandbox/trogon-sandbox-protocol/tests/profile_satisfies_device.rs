mod provider_profile_fixture;

use provider_profile_fixture::mock_profile;
use trogon_sandbox_contract::{CapabilityNeed, CapabilityRequirements, CapabilitySupport};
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
