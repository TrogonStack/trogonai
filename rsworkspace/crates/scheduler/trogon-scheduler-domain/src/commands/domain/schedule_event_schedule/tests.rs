use super::*;
use crate::commands::domain::TzdbVersion;

macro_rules! expect_schedule_kind {
    ($kind:expr, $variant:path, $message:literal) => {
        match $kind {
            $variant(inner) => inner,
            _ => panic!($message),
        }
    };
}

fn at() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc)
}

#[test]
fn converts_at_and_every_schedules_to_proto() {
    let at_proto = v1::Schedule::try_from(&ScheduleEventSchedule::At { at: at() }).unwrap();
    let every_proto = v1::Schedule::try_from(&ScheduleEventSchedule::Every {
        every: EveryDuration::new(std::time::Duration::from_secs(30)).unwrap(),
        starts_at: None,
    })
    .unwrap();

    let inner = expect_schedule_kind!(at_proto.kind.unwrap(), v1::schedule::Kind::At, "expected at schedule");
    let timestamp = inner.at.as_option().unwrap();
    assert_eq!(timestamp.seconds, 1_767_225_600);
    assert_eq!(timestamp.nanos, 0);

    let inner = expect_schedule_kind!(
        every_proto.kind.unwrap(),
        v1::schedule::Kind::Every,
        "expected every schedule"
    );
    assert_eq!(inner.every.as_option().unwrap().seconds, 30);
}

#[test]
fn converts_cron_and_rrule_schedules_to_proto() {
    let cron_proto = v1::Schedule::try_from(&ScheduleEventSchedule::Cron {
        expr: CronExpression::new("0 0 * * * *").unwrap(),
        timezone: Some(ScheduleTimezone::new("UTC").unwrap()),
    })
    .unwrap();
    let rrule_proto = v1::Schedule::try_from(&ScheduleEventSchedule::RRule {
        dtstart: at(),
        rrule: RRuleExpression::new("FREQ=DAILY;COUNT=2").unwrap(),
        timezone: Some(RRuleTimezone::new("UTC").unwrap()),
        rdate: vec![at()],
        exdate: vec![at()],
    })
    .unwrap();

    let inner = expect_schedule_kind!(
        cron_proto.kind.unwrap(),
        v1::schedule::Kind::Cron,
        "expected cron schedule"
    );
    assert_eq!(inner.expr, "0 0 * * * *");
    assert_eq!(inner.timezone.as_option().unwrap().id, "UTC");
    assert_eq!(
        inner.timezone.as_option().unwrap().version,
        TzdbVersion::current().as_str()
    );

    let inner = expect_schedule_kind!(
        rrule_proto.kind.unwrap(),
        v1::schedule::Kind::Rrule,
        "expected rrule schedule"
    );
    assert_eq!(inner.rrule, "FREQ=DAILY;COUNT=2");
    assert_eq!(inner.timezone.as_option().unwrap().id, "UTC");
    assert_eq!(
        inner.timezone.as_option().unwrap().version,
        TzdbVersion::current().as_str()
    );
    assert_eq!(inner.rdate.len(), 1);
    assert_eq!(inner.exdate.len(), 1);
}

#[test]
fn every_starts_at_is_carried_to_proto_and_absent_stays_absent() {
    let anchored = v1::Schedule::try_from(&ScheduleEventSchedule::Every {
        every: EveryDuration::new(std::time::Duration::from_secs(30)).unwrap(),
        starts_at: Some(EveryStartsAt::new(at()).unwrap()),
    })
    .unwrap();
    let plain = v1::Schedule::try_from(&ScheduleEventSchedule::Every {
        every: EveryDuration::new(std::time::Duration::from_secs(30)).unwrap(),
        starts_at: None,
    })
    .unwrap();

    let anchored = expect_schedule_kind!(anchored.kind.unwrap(), v1::schedule::Kind::Every, "expected every");
    let plain = expect_schedule_kind!(plain.kind.unwrap(), v1::schedule::Kind::Every, "expected every");
    assert_eq!(anchored.starts_at.as_option().unwrap().seconds, 1_767_225_600);
    assert!(plain.starts_at.as_option().is_none());
}

#[test]
fn every_starts_at_range_is_the_protobuf_timestamp_range() {
    let min = chrono::DateTime::from_timestamp(-62_135_596_800, 0).unwrap();
    let max = chrono::DateTime::from_timestamp(253_402_300_799, 999_999_999).unwrap();
    let below = chrono::DateTime::from_timestamp(-62_135_596_801, 0).unwrap();
    let above = chrono::DateTime::from_timestamp(253_402_300_800, 0).unwrap();

    assert!(EveryStartsAt::new(min).is_ok());
    assert!(EveryStartsAt::new(max).is_ok());
    assert!(EveryStartsAt::new(below).is_err());
    assert!(EveryStartsAt::new(above).is_err());
    assert!(crate::commands::domain::Schedule::every_from(std::time::Duration::from_secs(60), above).is_err());
}
