#[test]
fn the_profile_advertises_no_volume_modes() {
    assert!(super::PROFILE.volume.supported_modes.is_empty());
}
