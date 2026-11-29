use super::*;

#[test]
fn a_schedule_that_carries_nothing_is_still_written_as_an_object() {
    assert_eq!(
        serde_json::to_string(&NotifySchedule::OnMatch).expect("a schedule writes down"),
        r#"{"on_match":{}}"#
    );
    let every = NotifySchedule::EveryNChecks(NonZeroU32::new(3).expect("some checks"));
    let written = serde_json::to_string(&every).expect("a schedule writes down");
    assert_eq!(written, r#"{"every_n_checks":3}"#);
    assert_eq!(
        serde_json::from_str::<NotifySchedule>(&written).expect("and reads back"),
        every
    );
}

#[test]
fn a_lifetime_that_carries_nothing_is_still_written_as_an_object() {
    assert_eq!(
        serde_json::to_string(&MonitorLifetime::UntilMatch).expect("a lifetime writes down"),
        r#"{"until_match":{}}"#
    );
}
