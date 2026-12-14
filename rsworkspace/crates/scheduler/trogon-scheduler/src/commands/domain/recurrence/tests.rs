use buffa::MessageField;

use super::*;
use crate::commands::domain::{RRuleDateTime, RRuleExpression, RRuleTimezone, Schedule, ScheduleEventSchedule};

fn instant(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw).unwrap().with_timezone(&Utc)
}

fn proto_schedule(schedule: Schedule) -> v1::Schedule {
    v1::Schedule::try_from(&ScheduleEventSchedule::from(&schedule)).unwrap()
}

fn plan(schedule: &v1::Schedule, cursor: OccurrenceCursor) -> Result<RecurrenceStep, RecurrenceError> {
    Recurrence::try_from(schedule)?.plan_next(cursor)
}

/// A first-occurrence cursor whose grace window starts exactly at `raw`.
fn first_due_at(raw: &str) -> OccurrenceCursor {
    OccurrenceCursor::first(instant(raw) + PAST_OCCURRENCE_GRACE)
}

fn occurrence(at: &str) -> RecurrenceStep {
    RecurrenceStep::Occurrence { at: instant(at) }
}

#[test]
fn daily_rrule_returns_the_next_occurrence_at_or_after_the_cursor() {
    let schedule = proto_schedule(Schedule::rrule("2026-01-01T00:00:00Z", "FREQ=DAILY;COUNT=3", None).unwrap());

    let next = plan(&schedule, first_due_at("2026-01-01T12:00:00Z")).unwrap();

    assert_eq!(next, occurrence("2026-01-02T00:00:00Z"));
}

#[test]
fn at_or_after_cursor_includes_an_occurrence_exactly_on_the_cursor() {
    let schedule = proto_schedule(Schedule::rrule("2026-01-01T00:00:00Z", "FREQ=DAILY;COUNT=3", None).unwrap());

    let next = plan(&schedule, first_due_at("2026-01-01T00:00:00Z")).unwrap();

    assert_eq!(next, occurrence("2026-01-01T00:00:00Z"));
}

#[test]
fn strict_after_cursor_does_not_repeat_the_fired_occurrence() {
    let schedule = proto_schedule(Schedule::rrule("2026-01-01T00:00:00Z", "FREQ=DAILY;COUNT=2", None).unwrap());

    let next = plan(&schedule, OccurrenceCursor::after(instant("2026-01-01T00:00:00Z"))).unwrap();

    assert_eq!(next, occurrence("2026-01-02T00:00:00Z"));
}

#[test]
fn exhausted_rrule_is_reported() {
    let schedule = proto_schedule(Schedule::rrule("2026-01-01T00:00:00Z", "FREQ=DAILY;COUNT=2", None).unwrap());

    let next = plan(&schedule, OccurrenceCursor::after(instant("2026-01-02T00:00:00Z"))).unwrap();

    assert_eq!(next, RecurrenceStep::Exhausted);
}

#[test]
fn rdate_and_exdate_adjust_the_next_occurrence() {
    let schedule = proto_schedule(Schedule::RRule {
        dtstart: RRuleDateTime::new("dtstart", "2026-01-01T00:00:00Z").unwrap(),
        rrule: RRuleExpression::new("FREQ=DAILY;COUNT=2").unwrap(),
        timezone: None,
        rdate: vec![RRuleDateTime::new("rdate", "2026-01-04T00:00:00Z").unwrap()],
        exdate: vec![RRuleDateTime::new("exdate", "2026-01-02T00:00:00Z").unwrap()],
    });

    let next = plan(&schedule, OccurrenceCursor::after(instant("2026-01-01T00:00:00Z"))).unwrap();

    assert_eq!(next, occurrence("2026-01-04T00:00:00Z"));
}

#[test]
fn timezone_expansion_preserves_wall_clock_across_dst() {
    let schedule = proto_schedule(Schedule::RRule {
        dtstart: RRuleDateTime::new("dtstart", "2026-03-07T14:00:00Z").unwrap(),
        rrule: RRuleExpression::new("FREQ=DAILY;COUNT=3").unwrap(),
        timezone: Some(RRuleTimezone::new("America/New_York").unwrap()),
        rdate: Vec::new(),
        exdate: Vec::new(),
    });

    let next = plan(&schedule, first_due_at("2026-03-08T12:00:00Z")).unwrap();

    assert_eq!(next, occurrence("2026-03-08T13:00:00Z"));
}

#[test]
fn at_plans_its_instant_while_inside_the_grace_window() {
    let schedule = proto_schedule(Schedule::At {
        at: instant("2026-01-01T00:00:00Z"),
    });

    for now in ["2025-12-31T00:00:00Z", "2026-01-01T00:04:59Z"] {
        let next = plan(&schedule, OccurrenceCursor::first(instant(now))).unwrap();
        assert_eq!(next, occurrence("2026-01-01T00:00:00Z"), "{now}");
    }
}

#[test]
fn at_older_than_the_grace_window_is_exhausted() {
    let schedule = proto_schedule(Schedule::At {
        at: instant("2026-01-01T00:00:00Z"),
    });

    let boundary = plan(
        &schedule,
        OccurrenceCursor::first(instant("2026-01-01T00:00:00Z") + PAST_AT_GRACE),
    )
    .unwrap();
    let older = plan(&schedule, OccurrenceCursor::first(instant("2026-01-02T00:00:00Z"))).unwrap();

    assert_eq!(boundary, RecurrenceStep::Exhausted);
    assert_eq!(older, RecurrenceStep::Exhausted);
}

#[test]
fn at_is_exhausted_once_its_occurrence_is_recorded() {
    let schedule = proto_schedule(Schedule::At {
        at: instant("2026-01-01T00:00:00Z"),
    });

    let next = plan(&schedule, OccurrenceCursor::after(instant("2026-01-01T00:00:00Z"))).unwrap();

    assert_eq!(next, RecurrenceStep::Exhausted);
}

#[test]
fn every_plans_one_interval_after_now_then_after_each_occurrence() {
    let schedule = proto_schedule(Schedule::every(std::time::Duration::from_secs(90)).unwrap());

    let first = plan(&schedule, OccurrenceCursor::first(instant("2026-01-01T00:00:00Z"))).unwrap();
    let following = plan(&schedule, OccurrenceCursor::after(instant("2026-01-01T00:01:30Z"))).unwrap();

    assert_eq!(first, occurrence("2026-01-01T00:01:30Z"));
    assert_eq!(following, occurrence("2026-01-01T00:03:00Z"));
}

#[test]
fn cron_without_timezone_plans_in_utc() {
    let schedule = proto_schedule(Schedule::cron("0 0 * * * *", None).unwrap());

    let first = plan(&schedule, OccurrenceCursor::first(instant("2026-01-01T00:30:00Z"))).unwrap();
    let following = plan(&schedule, OccurrenceCursor::after(instant("2026-01-01T01:00:00Z"))).unwrap();

    assert_eq!(first, occurrence("2026-01-01T01:00:00Z"));
    assert_eq!(following, occurrence("2026-01-01T02:00:00Z"));
}

#[test]
fn cron_first_occurrence_inside_the_grace_window_is_kept() {
    let schedule = proto_schedule(Schedule::cron("0 0 * * * *", None).unwrap());

    let next = plan(&schedule, first_due_at("2026-01-01T01:00:00Z")).unwrap();

    assert_eq!(next, occurrence("2026-01-01T01:00:00Z"));
}

#[test]
fn cron_timezone_keeps_wall_clock_across_dst() {
    let schedule = proto_schedule(Schedule::cron("0 0 9 * * *", Some("America/New_York".to_string())).unwrap());

    let before_dst = plan(&schedule, OccurrenceCursor::first(instant("2026-03-06T15:00:00Z"))).unwrap();
    let after_dst = plan(&schedule, OccurrenceCursor::after(instant("2026-03-07T14:00:00Z"))).unwrap();

    assert_eq!(before_dst, occurrence("2026-03-07T14:00:00Z"));
    assert_eq!(after_dst, occurrence("2026-03-08T13:00:00Z"));
}

#[test]
fn malformed_cron_expression_is_rejected() {
    let schedule = v1::Schedule {
        catchup_window: Default::default(),
        kind: Some(
            v1::schedule::Cron {
                expr: "not a cron".to_string(),
                timezone: MessageField::default(),
            }
            .into(),
        ),
    };

    assert!(matches!(
        Recurrence::try_from(&schedule).unwrap_err(),
        RecurrenceError::CronExpression { .. }
    ));
}

#[test]
fn malformed_rrule_expression_is_rejected() {
    let schedule = v1::Schedule {
        catchup_window: Default::default(),
        kind: Some(
            v1::schedule::RRule {
                dtstart: MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&instant(
                    "2026-01-01T00:00:00Z",
                ))),
                rrule: "FREQ=INVALID".to_string(),
                timezone: MessageField::default(),
                rdate: Vec::new(),
                exdate: Vec::new(),
            }
            .into(),
        ),
    };

    assert!(matches!(
        plan(&schedule, first_due_at("2026-01-01T00:00:00Z")).unwrap_err(),
        RecurrenceError::Expansion { .. }
    ));
}

#[test]
fn invalid_rrule_timezone_is_rejected() {
    let schedule = v1::Schedule {
        catchup_window: Default::default(),
        kind: Some(
            v1::schedule::RRule {
                dtstart: MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&instant(
                    "2026-01-01T00:00:00Z",
                ))),
                rrule: "FREQ=DAILY;COUNT=1".to_string(),
                timezone: MessageField::some(trogonai_proto::google::r#type::TimeZone {
                    id: "Not/AZone".to_string(),
                    version: String::new(),
                }),
                rdate: Vec::new(),
                exdate: Vec::new(),
            }
            .into(),
        ),
    };

    assert_eq!(
        Recurrence::try_from(&schedule).unwrap_err(),
        RecurrenceError::Timezone {
            id: "Not/AZone".to_string()
        }
    );
}
