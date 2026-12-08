use super::*;
use crate::constants;

#[test]
fn parses_and_prints_the_same_lane() {
    let big = lane("big=slots:8,min-cpu=4,max=2");
    assert_eq!(big.kind, LaneKind::Slots);
    assert_eq!((big.size, big.min_cpu, big.max_running), (8, 4, Some(2)));
    assert_eq!(big.to_string(), "big=slots:8,min-cpu=4,max=2");
    assert_eq!(lane("small=pool:4").to_string(), "small=pool:4,min-cpu=1");
}

#[test]
fn a_lane_without_a_size_gets_the_host_cpu() {
    assert_eq!(lane("all=slots").size, 16);
    assert_eq!(lane("all=pool,min-cpu=1").size, 16);
}

#[test]
fn rejects_malformed_lanes() {
    for bad in ["big", "big=heap:4", "big=slots:x", "big=slots:4,depth=2", "=pool:4"] {
        assert!(bad.parse::<LaneSpec>().is_err(), "{bad} parsed");
    }
}

#[test]
fn a_lane_set_must_route_every_request_once() {
    assert!(
        validate(vec![lane("big=slots,min-cpu=4")]).is_err(),
        "nothing takes 1 cpu"
    );
    assert!(validate(vec![lane("a=slots"), lane("b=pool:4")]).is_err());
    assert!(validate(vec![lane("a=slots,min-cpu=4"), lane("a=pool:4")]).is_err());
    assert!(validate(vec![lane("p=pool:0")]).is_err());
    assert!(validate(vec![]).is_err());
    let defaults = constants::DEFAULT_LANES.iter().map(|s| lane(s)).collect();
    assert_eq!(validate(defaults).unwrap()[0].name, "big", "highest threshold first");
}
