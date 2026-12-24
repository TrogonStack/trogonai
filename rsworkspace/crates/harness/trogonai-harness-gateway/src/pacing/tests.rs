use super::*;

const FLOOR: Option<Duration> = Some(Duration::from_secs(3));

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn learned(provider: [u8; 32]) -> Duration {
    with_schedules(|schedules| {
        schedules
            .get(&provider)
            .map_or(Duration::ZERO, |schedule| schedule.learned)
    })
}

#[test]
fn the_first_request_to_a_provider_is_sent_at_once() {
    assert_eq!(reserve([11; 32], FLOOR, at(1000)), Duration::ZERO);
}

#[test]
fn requests_arriving_together_are_spaced_one_interval_apart() {
    let waits: Vec<_> = (0..3).map(|_| reserve([12; 32], FLOOR, at(1000))).collect();
    let interval = FLOOR.expect("floor");
    assert_eq!(waits, [Duration::ZERO, interval, interval * 2]);
}

#[test]
fn a_request_after_the_interval_has_passed_waits_for_nothing() {
    reserve([13; 32], FLOOR, at(1000));
    assert_eq!(reserve([13; 32], FLOOR, at(1004)), Duration::ZERO);
}

#[test]
fn a_request_inside_the_interval_waits_out_the_rest_of_it() {
    reserve([14; 32], FLOOR, at(1000));
    assert_eq!(reserve([14; 32], FLOOR, at(1001)), Duration::from_secs(2));
}

#[test]
fn a_wall_clock_stepped_backwards_costs_at_most_one_interval() {
    reserve([15; 32], FLOOR, at(10_000));
    assert_eq!(reserve([15; 32], FLOOR, at(1000)), FLOOR.expect("floor"));
}

#[test]
fn providers_are_paced_independently() {
    reserve([16; 32], FLOOR, at(1000));
    assert_eq!(reserve([17; 32], FLOOR, at(1000)), Duration::ZERO);
}

#[test]
fn a_provider_that_never_throttles_is_never_paced() {
    for _ in 0..5 {
        assert_eq!(reserve([18; 32], None, at(1000)), Duration::ZERO);
        accepted([18; 32]);
    }
    assert!(
        with_schedules(|schedules| !schedules.contains_key(&[18; 32])),
        "an unpaced provider leaves no state behind"
    );
}

#[test]
fn a_throttle_starts_pacing_and_another_doubles_it_up_to_the_ceiling() {
    let provider = [19; 32];
    reserve(provider, None, at(1000));
    throttled(provider, at(1000), None);
    assert_eq!(learned(provider), LEARNED_START);
    assert_eq!(reserve(provider, None, at(1000)), LEARNED_START);
    throttled(provider, at(1000), None);
    assert_eq!(learned(provider), LEARNED_START * 2);
    for _ in 0..10 {
        throttled(provider, at(1000), None);
    }
    assert_eq!(learned(provider), LEARNED_MAX);
}

#[test]
fn a_provider_that_names_its_wait_is_never_spaced_wider_than_it_asked() {
    let provider = [23; 32];
    let asked = Some(Duration::from_secs(1));
    for _ in 0..10 {
        throttled(provider, at(1000), asked);
    }
    assert_eq!(learned(provider), Duration::from_secs(1));
    assert_eq!(reserve(provider, None, at(1000)), Duration::from_secs(1));
}

#[test]
fn a_long_named_wait_still_caps_how_fast_pacing_grows() {
    let provider = [24; 32];
    throttled(provider, at(1000), Some(Duration::from_secs(40)));
    assert_eq!(
        learned(provider),
        LEARNED_START,
        "a window that resets in 40s is not a 40s gap between requests"
    );
    assert_eq!(
        reserve(provider, None, at(1000)),
        LEARNED_MAX,
        "but nothing is sent before the provider said, up to the ceiling"
    );
}

#[test]
fn successes_relax_learned_pacing_until_it_switches_off() {
    let provider = [20; 32];
    throttled(provider, at(1000), None);
    accepted(provider);
    assert!(learned(provider) < LEARNED_START);
    assert!(!learned(provider).is_zero());
    for _ in 0..30 {
        accepted(provider);
    }
    assert_eq!(learned(provider), Duration::ZERO);
    assert_eq!(reserve(provider, None, at(5000)), Duration::ZERO);
}

#[test]
fn a_configured_floor_holds_after_learned_pacing_relaxes() {
    let provider = [21; 32];
    throttled(provider, at(1000), None);
    for _ in 0..30 {
        accepted(provider);
    }
    reserve(provider, FLOOR, at(5000));
    assert_eq!(reserve(provider, FLOOR, at(5000)), FLOOR.expect("floor"));
}

#[test]
fn a_learned_interval_longer_than_the_floor_wins() {
    let provider = [22; 32];
    for _ in 0..3 {
        throttled(provider, at(1000), None);
    }
    reserve(provider, FLOOR, at(2000));
    assert_eq!(reserve(provider, FLOOR, at(2000)), LEARNED_START * 4);
}
