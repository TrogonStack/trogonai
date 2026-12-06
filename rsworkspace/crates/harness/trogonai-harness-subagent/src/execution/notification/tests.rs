use super::*;

fn child(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a child id is a name")
}

fn work(raw: &str) -> OperationId {
    OperationId::new(raw).expect("a work id is text")
}

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

#[test]
fn registering_keeps_exact_child_and_work_identities() {
    let mut schedules = NotificationSchedules::new();

    schedules.register(&child("child"), &work("work-a"), at(100));
    schedules.register(&child("child"), &work("work-b"), at(200));
    schedules.register(&child("child"), &work("work-a"), at(150));

    assert_eq!(schedules.len(), 2);
    assert_eq!(
        schedules.schedules()[0],
        NotificationSchedule {
            child_id: child("child"),
            work_id: work("work-a"),
            next_check_ms: at(150),
        }
    );
    assert_eq!(schedules.schedules()[1].next_check_ms, at(200));
}

#[test]
fn the_same_work_under_two_children_is_two_registrations() {
    let mut schedules = NotificationSchedules::new();

    schedules.register(&child("close-policy"), &work("cleanup-work"), at(100));
    schedules.register(&child("detach-policy"), &work("cleanup-work"), at(100));

    assert_eq!(schedules.len(), 2);
    assert!(schedules.remove_work(&child("close-policy"), &work("cleanup-work")));
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules.schedules()[0].child_id, child("detach-policy"));
}

#[test]
fn only_what_is_due_by_now_is_due() {
    let mut schedules = NotificationSchedules::new();
    for index in 0..600 {
        let due = if index < 300 { 100 } else { 1_000 };
        schedules.register(
            &child(&format!("active-{index}")),
            &work(&format!("work-{index}")),
            at(due),
        );
    }

    assert_eq!(schedules.len(), 600);
    assert_eq!(schedules.due(at(100)).len(), 300);
    assert_eq!(schedules.due(at(1_000)).len(), 600);
    assert!(schedules.due(at(99)).is_empty());
    assert_eq!(schedules.len(), 600, "reading what is due registers and stops nothing");
}

#[test]
fn nothing_is_due_and_nothing_is_next_while_nothing_is_registered() {
    let schedules = NotificationSchedules::new();

    assert!(schedules.is_empty());
    assert!(schedules.due(at(i64::MAX)).is_empty());
    assert_eq!(schedules.next_check_ms(), None);
}

#[test]
fn the_next_check_is_the_soonest_one_registered() {
    let mut schedules = NotificationSchedules::new();

    schedules.register(&child("child"), &work("late"), at(1_000));
    schedules.register(&child("child"), &work("soon"), at(200));
    schedules.register(&child("child"), &work("later"), at(10_000));

    assert_eq!(schedules.next_check_ms(), Some(at(200)));
}

#[test]
fn waking_a_child_brings_its_work_forward_and_leaves_other_children_alone() {
    let mut schedules = NotificationSchedules::new();
    schedules.register(&child("woken"), &work("far"), at(10_000));
    schedules.register(&child("woken"), &work("near"), at(5));
    schedules.register(&child("other"), &work("far"), at(10_000));

    assert!(schedules.wake(&child("woken"), at(100)));

    assert_eq!(schedules.schedules()[0].next_check_ms, at(100));
    assert_eq!(
        schedules.schedules()[1].next_check_ms,
        at(5),
        "a report already due sooner stays due sooner"
    );
    assert_eq!(schedules.schedules()[2].next_check_ms, at(10_000));
}

#[test]
fn waking_a_child_with_nothing_registered_changes_nothing() {
    let mut schedules = NotificationSchedules::new();
    schedules.register(&child("child"), &work("work"), at(1_000));

    assert!(!schedules.wake(&child("stranger"), at(0)));
    assert_eq!(schedules.next_check_ms(), Some(at(1_000)));
}

#[test]
fn rescheduling_reaches_only_the_pair_named() {
    let mut schedules = NotificationSchedules::new();
    schedules.register(&child("child"), &work("work-a"), at(100));
    schedules.register(&child("child"), &work("work-b"), at(100));

    assert!(schedules.reschedule(&child("child"), &work("work-a"), at(2_000)));
    assert!(!schedules.reschedule(&child("child"), &work("gone"), at(2_000)));

    assert_eq!(schedules.schedules()[0].next_check_ms, at(2_000));
    assert_eq!(schedules.schedules()[1].next_check_ms, at(100));
}

#[test]
fn a_retry_is_due_the_retry_delay_after_the_attempt_that_failed() {
    let mut schedules = NotificationSchedules::new();
    schedules.register(&child("child"), &work("work"), at(100));

    assert!(schedules.retry(&child("child"), &work("work"), at(100)));

    assert_eq!(schedules.next_check_ms(), Some(at(125)));
}

#[test]
fn a_retry_at_the_last_moment_there_is_stays_at_it() {
    let mut schedules = NotificationSchedules::new();
    schedules.register(&child("child"), &work("work"), at(0));

    assert!(schedules.retry(&child("child"), &work("work"), at(i64::MAX)));

    assert_eq!(schedules.next_check_ms(), Some(at(i64::MAX)));
}

#[test]
fn retrying_something_no_longer_registered_registers_nothing() {
    let mut schedules = NotificationSchedules::new();

    assert!(!schedules.retry(&child("child"), &work("work"), at(0)));
    assert!(schedules.is_empty());
}

#[test]
fn removing_a_child_removes_every_unit_of_work_it_had() {
    let mut schedules = NotificationSchedules::new();
    schedules.register(&child("child"), &work("work-a"), at(100));
    schedules.register(&child("child"), &work("work-b"), at(200));
    schedules.register(&child("other"), &work("work-a"), at(300));

    assert!(schedules.remove_child(&child("child")));
    assert!(!schedules.remove_child(&child("child")));

    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules.schedules()[0].child_id, child("other"));
}

#[test]
fn removing_one_unit_of_work_leaves_the_rest_of_its_child_registered() {
    let mut schedules = NotificationSchedules::new();
    schedules.register(&child("child"), &work("work-a"), at(100));
    schedules.register(&child("child"), &work("work-b"), at(200));

    assert!(schedules.remove_work(&child("child"), &work("work-a")));
    assert!(!schedules.remove_work(&child("child"), &work("work-a")));

    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules.schedules()[0].work_id, work("work-b"));
}
#[test]
fn a_busy_lock_an_unreachable_store_and_an_undecided_commit_are_worth_another_attempt() {
    for error in [Error::LockBusy, Error::StoreUnavailable, Error::CommitIndeterminate] {
        assert!(is_retryable_notification_poll_error(&error), "{error:?}");
    }
}

#[test]
fn every_other_refusal_stops_the_registration() {
    for error in [
        Error::SessionNotFound,
        Error::InvalidRequest,
        Error::LockUnsupported,
        Error::InvalidRecord,
        Error::CapacityExceeded,
        Error::StaleCursor,
        Error::ContextTooLarge,
        Error::OperationReplayExpired,
    ] {
        assert!(!is_retryable_notification_poll_error(&error), "{error:?}");
    }
}
