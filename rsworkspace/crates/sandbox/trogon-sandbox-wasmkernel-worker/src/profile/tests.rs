use trogon_sandbox_contract::CapabilityRequirements;
use trogon_sandbox_protocol::ProfileSatisfies as _;

use super::*;

#[test]
fn the_size_is_the_one_every_lease_gets() -> Result<(), Box<dyn std::error::Error>> {
    let profile = capability_profile(&"alpine".parse()?, 2, 512, NonZeroU32::MIN);
    let fits = |vcpu_millis| {
        profile.satisfies(&CapabilityRequirements {
            vcpu_millis: Some(vcpu_millis),
            ..CapabilityRequirements::default()
        })
    };
    assert!(fits(2000) && !fits(1000) && !fits(4000));
    let memory = profile.resources.memory_mib.map(|range| (range.min(), range.max()));
    assert_eq!(memory, Some((512, 512)));
    Ok(())
}
