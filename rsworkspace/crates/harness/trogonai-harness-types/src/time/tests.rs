use super::*;

#[test]
fn the_references_zero_reads_as_no_moment_at_all() {
    assert_eq!(UnixMillis::from_persisted(0), None);
    assert_eq!(
        UnixMillis::from_persisted(1_700_000_000_000),
        Some(UnixMillis::new(1_700_000_000_000)),
    );
}

#[test]
fn an_elapsed_span_is_a_duration_and_a_backwards_one_is_nothing() {
    let started = UnixMillis::new(1_000);
    let later = UnixMillis::new(4_500);

    assert_eq!(later.since(started), Some(Duration::from_millis(3_500)));
    assert_eq!(started.since(later), None);
    assert_eq!(started.since(started), Some(Duration::ZERO));
}

#[test]
fn a_host_clocks_answer_becomes_a_moment() {
    let time = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
    assert_eq!(
        UnixMillis::from_system_time(time),
        Some(UnixMillis::new(1_700_000_000_123)),
    );
    assert_eq!(UnixMillis::from_system_time(UNIX_EPOCH - Duration::from_secs(1)), None,);
}

#[test]
fn the_epoch_is_the_first_day_of_nineteen_seventy() {
    assert_eq!(CivilDate::from_unix_millis(0).to_string(), "1970-01-01");
}

#[test]
fn a_time_within_a_day_stays_on_that_day() {
    assert_eq!(CivilDate::from_unix_millis(MS_PER_DAY - 1).to_string(), "1970-01-01");
    assert_eq!(CivilDate::from_unix_millis(MS_PER_DAY).to_string(), "1970-01-02");
}

#[test]
fn a_time_before_the_epoch_lands_on_the_day_before() {
    assert_eq!(CivilDate::from_unix_millis(-1).to_string(), "1969-12-31");
    assert_eq!(CivilDate::from_unix_millis(-MS_PER_DAY).to_string(), "1969-12-31");
}

#[test]
fn leap_days_are_days() {
    assert_eq!(
        CivilDate::from_unix_days(11_016).to_string(),
        "2000-02-29",
        "2000 is a leap year because it divides by 400"
    );
    assert_eq!(CivilDate::from_unix_days(19_782).to_string(), "2024-02-29");
}

#[test]
fn known_timestamps_land_on_their_known_dates() {
    assert_eq!(CivilDate::from_unix_millis(1_700_000_000_000).to_string(), "2023-11-14");
    assert_eq!(CivilDate::from_unix_millis(946_684_800_000).to_string(), "2000-01-01");
}

#[test]
fn a_moment_carries_the_time_of_day_the_date_alone_drops() {
    assert_eq!(CivilDateTime::from_unix_seconds(0).to_string(), "1970-01-01T00:00:00Z");
    assert_eq!(
        CivilDateTime::from_unix_seconds(1_622_924_906).to_string(),
        "2021-06-05T20:28:26Z"
    );
    assert_eq!(
        CivilDateTime::from_unix_seconds(SECS_PER_DAY - 1).to_string(),
        "1970-01-01T23:59:59Z"
    );
}

#[test]
fn a_moment_before_the_epoch_counts_forward_from_the_day_before() {
    assert_eq!(CivilDateTime::from_unix_seconds(-1).to_string(), "1969-12-31T23:59:59Z");
}

#[test]
fn milliseconds_are_dropped_rather_than_rounded() {
    assert_eq!(
        CivilDateTime::from_unix_millis(UnixMillis::new(1_622_924_906_999)).to_string(),
        "2021-06-05T20:28:26Z"
    );
    assert_eq!(
        CivilDateTime::from_unix_millis(UnixMillis::new(-1)).to_string(),
        "1969-12-31T23:59:59Z"
    );
}

#[test]
fn every_day_of_a_year_is_reached_exactly_once() {
    let mut day = CivilDate::from_unix_days(0);
    for offset in 1..=800 {
        let next = CivilDate::from_unix_days(offset);
        assert!(next > day, "{next:?} should follow {day:?}");
        assert!((1..=12).contains(&next.month), "{next:?} has a real month");
        assert!((1..=31).contains(&next.day), "{next:?} has a real day");
        day = next;
    }
}
