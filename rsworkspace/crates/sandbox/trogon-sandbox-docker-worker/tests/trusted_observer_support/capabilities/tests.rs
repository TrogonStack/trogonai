use super::*;

fn set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn host(cap_drop: &[&str], cap_add: &[&str]) -> HostConfig {
    HostConfig {
        cap_drop: Some(cap_drop.iter().map(|value| (*value).to_owned()).collect()),
        cap_add: Some(cap_add.iter().map(|value| (*value).to_owned()).collect()),
        ..Default::default()
    }
}

#[test]
fn normalized_profile_rejects_missing_retained_add_and_extra_default() {
    let retained = set(&["CHOWN", "NET_RAW"]);
    let dropped: Vec<&str> = ROOTLESS_DEFAULT_CAPABILITIES
        .into_iter()
        .filter(|cap| *cap != "CHOWN")
        .collect();
    assert!(!capability_profile_holds(&host(&dropped, &[]), &retained));
    assert!(capability_profile_holds(&host(&dropped, &["NET_RAW"]), &retained));
    let extra = set(&["CHOWN"]);
    let dropped: Vec<&str> = ROOTLESS_DEFAULT_CAPABILITIES
        .into_iter()
        .filter(|cap| *cap != "CHOWN" && *cap != "DAC_OVERRIDE")
        .collect();
    assert!(!capability_profile_holds(&host(&dropped, &[]), &extra));
}

#[test]
fn probe_capability_masks_reject_unexpected_extra_and_missing_bits() {
    let full = (1u64 << 41) - 1;
    assert!(probe_capability_masks_hold(full, 0, 40));
    assert!(!probe_capability_masks_hold(full | (1u64 << 41), 0, 40));
    assert!(!probe_capability_masks_hold(full & !(1u64 << 19), 0, 40));
    assert!(!probe_capability_masks_hold(full, 1, 40));
    assert!(probe_capability_masks_hold((1u64 << 38) - 1, 0, 37));
    assert!(!probe_capability_masks_hold((1u64 << 38) - 1, 0, 40));
    assert!(probe_capability_masks_hold((1u64 << 42) - 1, 0, 41));
    assert!(probe_capability_masks_hold(u64::MAX, 0, 63));
    assert!(!probe_capability_masks_hold(u64::MAX, 0, 64));
}
