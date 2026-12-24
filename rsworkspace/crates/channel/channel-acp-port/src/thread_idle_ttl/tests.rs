use super::ThreadIdleTtl;
use std::time::Duration;

#[test]
fn the_ttl_is_a_positive_number_of_hours() {
    assert_eq!("2".parse::<ThreadIdleTtl>().expect("ttl").as_secs(), 7200);
    assert!("0".parse::<ThreadIdleTtl>().is_err(), "forgetting at once is not a ttl");
    assert_eq!(ThreadIdleTtl::default().as_secs(), 7 * 24 * 3600, "a week by default");
}

#[test]
fn sweeps_are_a_fraction_of_the_ttl_between_a_minute_and_an_hour() {
    assert_eq!(ThreadIdleTtl::default().sweep_every(), Duration::from_secs(3600));
    assert_eq!(
        "1".parse::<ThreadIdleTtl>().expect("ttl").sweep_every(),
        Duration::from_secs(150)
    );
}

#[test]
fn a_thread_is_idle_once_it_was_last_active_a_ttl_ago() {
    let ttl = "1".parse::<ThreadIdleTtl>().expect("ttl");
    assert_eq!(ttl.idle_since(10_000), 10_000 - 3600);
}
