use super::*;

#[test]
fn profile_advertises_the_configured_memory_and_template() -> Result<(), Box<dyn std::error::Error>> {
    let profile = capability_profile(CelestoSize::Small, "scratch", 4);

    assert_eq!(profile.resources.memory_mib, Some(ResourceRange::new(3815, 3815)?));
    assert_eq!(profile.placement.template.as_deref(), Some("scratch"));
    assert_eq!(
        profile.placement.image_kinds,
        [trogon_sandbox_contract::ImageKind::ProviderImage]
    );
    Ok(())
}
