use trogon_decider::testing::TestCase;
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode};

use super::{
    proto::{failed, issued, settled},
    *,
};

fn pending(step: &str, command: StepCommand, failures: u32) -> Pending {
    Pending {
        step: step.into(),
        command,
        command_id: format!("key.{step}"),
        failures,
        attempt: format!("attempt.{step}"),
        lease_until_ms: 50,
        retry_floor: None,
    }
}

fn held_by(pending: Pending, attempt: &str) -> Pending {
    Pending {
        attempt: attempt.into(),
        ..pending
    }
}

fn issue(after: Option<&str>, pending: Pending) -> IssueCommand {
    IssueCommand {
        stream: "b1.schedules".into(),
        lane: "l1".into(),
        after: after.map(Into::into),
        pending,
        replaces: None,
        now_ms: 0,
    }
}

fn take_over(pending: Pending, replaces: &str, now_ms: u64) -> IssueCommand {
    IssueCommand {
        replaces: Some(replaces.into()),
        now_ms,
        ..issue(None, pending)
    }
}

fn settle(after: Option<&str>, step: &str, outcome: StepOutcome) -> SettleStep {
    SettleStep {
        stream: "b1.schedules".into(),
        lane: "l1".into(),
        after: after.map(Into::into),
        step: step.into(),
        outcome,
        attempt: None,
    }
}

fn settle_as(attempt: &str, step: &str, outcome: StepOutcome) -> SettleStep {
    SettleStep {
        attempt: Some(attempt.into()),
        ..settle(None, step, outcome)
    }
}

fn retry(step: &str, failures: u32) -> Retry {
    Retry {
        step: step.into(),
        failures,
        next_at_ms: 99,
    }
}

fn fail(retry: Retry, attempt: &str) -> FailStep {
    FailStep {
        stream: "b1.watchers".into(),
        lane: "l1".into(),
        retry,
        attempt: attempt.into(),
    }
}

#[test]
fn a_new_lane_records_the_command_with_the_step_it_observed() {
    let command = pending("2", StepCommand::DeliverOccurrence, 0);
    TestCase::<IssueCommand>::new()
        .given_no_history()
        .when(issue(Some("1"), command.clone()))
        .then([issued("l1", Some("1"), &command)]);
}

#[test]
fn an_issued_command_blocks_a_different_decision_for_the_lane() {
    let first = pending("2", StepCommand::DeliverOccurrence, 0);
    TestCase::<IssueCommand>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(issue(Some("1"), pending("3", StepCommand::DeliverOccurrence, 0)))
        .then_error(ReactorDecideError::InFlight(first));
}

#[test]
fn a_replayed_issue_resumes_the_recorded_command() {
    let first = pending("2", StepCommand::DeliverOccurrence, 0);
    TestCase::<IssueCommand>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(issue(Some("1"), first.clone()))
        .then_error(ReactorDecideError::InFlight(first));
}

#[test]
fn a_delivery_gives_way_to_a_revocation_of_the_same_step() {
    let first = pending("2", StepCommand::DeliverOccurrence, 0);
    let revoke = pending("2", StepCommand::RevokeOccurrence, 0);
    TestCase::<IssueCommand>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(take_over(revoke.clone(), "attempt.2", 0))
        .then([issued("l1", None, &revoke)]);
}

#[test]
fn a_revocation_never_gives_way_to_a_delivery() {
    let revoke = pending("2", StepCommand::RevokeOccurrence, 0);
    TestCase::<IssueCommand>::new()
        .given([issued("l1", Some("1"), &revoke)])
        .when(take_over(
            pending("2", StepCommand::DeliverOccurrence, 0),
            "attempt.2",
            99,
        ))
        .then_error(ReactorDecideError::InFlight(revoke));
}

#[test]
fn a_settled_step_is_never_issued_again() {
    let first = pending("2", StepCommand::DeliverOccurrence, 0);
    TestCase::<IssueCommand>::new()
        .given([
            issued("l1", Some("1"), &first),
            settled("l1", "2", StepOutcome::Delivered, Some("attempt.2")),
        ])
        .when(issue(Some("1"), first))
        .then_error(ReactorDecideError::Settled(Some(StepOutcome::Delivered)));
}

#[test]
fn a_command_decided_on_an_old_step_is_stale() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    TestCase::<IssueCommand>::new()
        .given([
            issued("l1", Some("1"), &first),
            settled("l1", "2", StepOutcome::Delivered, Some("attempt.2")),
        ])
        .when(issue(Some("1"), pending("3", StepCommand::DeliverEvent, 0)))
        .then_error(ReactorDecideError::Stale);
}

#[test]
fn the_next_step_issues_from_the_settled_one() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    let next = pending("3", StepCommand::DeliverEvent, 0);
    TestCase::<IssueCommand>::new()
        .given([
            issued("l1", Some("1"), &first),
            settled("l1", "2", StepOutcome::Delivered, Some("attempt.2")),
        ])
        .when(issue(Some("2"), next.clone()))
        .then([issued("l1", Some("2"), &next)]);
}

#[test]
fn settling_the_issued_step_clears_it() {
    let first = pending("2", StepCommand::DeliverOccurrence, 0);
    TestCase::<SettleStep>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(settle_as("attempt.2", "2", StepOutcome::Delivered))
        .then([settled("l1", "2", StepOutcome::Delivered, Some("attempt.2"))]);
}

#[test]
fn settling_twice_reports_the_recorded_outcome() {
    let first = pending("2", StepCommand::DeliverOccurrence, 0);
    TestCase::<SettleStep>::new()
        .given([
            issued("l1", Some("1"), &first),
            settled("l1", "2", StepOutcome::Revoked, Some("attempt.2")),
        ])
        .when(settle_as("attempt.2", "2", StepOutcome::Delivered))
        .then_error(ReactorDecideError::Settled(Some(StepOutcome::Revoked)));
}

#[test]
fn settling_another_step_while_one_is_in_flight_is_rejected() {
    let first = pending("2", StepCommand::DeliverOccurrence, 0);
    TestCase::<SettleStep>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(settle(Some("1"), "3", StepOutcome::Skipped))
        .then_error(ReactorDecideError::InFlight(first));
}

#[test]
fn a_command_is_taken_over_only_once_its_lease_lapses() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    let next = held_by(first.clone(), "b");
    TestCase::<IssueCommand>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(take_over(next.clone(), "attempt.2", 49))
        .then_error(ReactorDecideError::InFlight(first.clone()));
    TestCase::<IssueCommand>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(take_over(next.clone(), "attempt.2", 50))
        .then([issued("l1", None, &next)]);
}

#[test]
fn a_takeover_naming_a_replaced_attempt_is_in_flight() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    let next = held_by(first.clone(), "b");
    TestCase::<IssueCommand>::new()
        .given([issued("l1", Some("1"), &first), issued("l1", None, &next)])
        .when(take_over(held_by(first, "c"), "attempt.2", 99))
        .then_error(ReactorDecideError::InFlight(next));
}

#[test]
fn a_replaced_attempt_cannot_settle_the_step() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    let next = held_by(first.clone(), "b");
    TestCase::<SettleStep>::new()
        .given([issued("l1", Some("1"), &first), issued("l1", None, &next)])
        .when(settle_as("attempt.2", "2", StepOutcome::Delivered))
        .then_error(ReactorDecideError::InFlight(next));
}

#[test]
fn a_skip_never_settles_a_pending_command() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    TestCase::<SettleStep>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(settle(Some("1"), "2", StepOutcome::Skipped))
        .then_error(ReactorDecideError::InFlight(first));
}

#[test]
fn a_skipped_step_settles_from_the_observed_one() {
    TestCase::<SettleStep>::new()
        .given_no_history()
        .when(settle(None, "4", StepOutcome::Skipped))
        .then([settled("l1", "4", StepOutcome::Skipped, None)]);
}

#[test]
fn a_skip_observed_on_an_old_step_is_stale() {
    TestCase::<SettleStep>::new()
        .given([settled("l1", "4", StepOutcome::Skipped, Some("attempt.4"))])
        .when(settle(Some("2"), "3", StepOutcome::Skipped))
        .then_error(ReactorDecideError::Stale);
}

#[test]
fn only_a_skip_settles_without_an_issued_command() {
    TestCase::<SettleStep>::new()
        .given_no_history()
        .when(settle(None, "4", StepOutcome::Delivered))
        .then_error(ReactorDecideError::Stale);
}

#[test]
fn a_failed_delivery_schedules_a_retry_with_its_failures() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    TestCase::<FailStep>::new()
        .given([issued("l1", Some("1"), &first)])
        .when(fail(retry("2", 1), "attempt.2"))
        .then([failed("l1", &retry("2", 1), "attempt.2")]);
}

#[test]
fn a_late_failure_of_a_replaced_attempt_is_ignored() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    let next = held_by(first.clone(), "b");
    TestCase::<FailStep>::new()
        .given([issued("l1", Some("1"), &first), issued("l1", None, &next)])
        .when(fail(retry("2", 1), "attempt.2"))
        .then_error(ReactorDecideError::InFlight(next));
}

#[test]
fn a_failure_after_the_step_settled_reports_the_outcome() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    TestCase::<FailStep>::new()
        .given([
            issued("l1", Some("1"), &first),
            settled("l1", "2", StepOutcome::Delivered, Some("attempt.2")),
        ])
        .when(fail(retry("2", 1), "attempt.2"))
        .then_error(ReactorDecideError::Settled(Some(StepOutcome::Delivered)));
}

#[test]
fn a_dead_letter_cannot_fail() {
    let dead = pending("2", StepCommand::DeadLetterEvent, 3);
    TestCase::<FailStep>::new()
        .given([issued("l1", Some("1"), &dead)])
        .when(fail(retry("2", 4), "attempt.2"))
        .then_error(ReactorDecideError::InFlight(dead));
}

#[test]
fn a_retry_keeps_the_observed_step_and_counts_failures_per_step() {
    let first = pending("2", StepCommand::DeliverEvent, 0);
    let state = [
        issued("l1", Some("1"), &first),
        failed("l1", &retry("2", 2), "attempt.2"),
    ]
    .iter()
    .try_fold(ReactorState::default(), trogon_decider::Evolve::evolve)
    .unwrap();
    let lane = state.lane("l1");
    assert_eq!(lane.after.as_deref(), Some("1"));
    assert_eq!(lane.failures("2"), 2);
    assert_eq!(lane.failures("3"), 0);
    assert!(lane.pending.is_none());
}

#[test]
fn the_snapshot_round_trips_every_lane() {
    let events = [
        issued("l1", Some("1"), &pending("2", StepCommand::DeliverEvent, 1)),
        settled("l2", "7", StepOutcome::DeadLettered, Some("attempt.7")),
        issued("l3", Some("4"), &pending("5", StepCommand::DeliverEvent, 0)),
        failed("l3", &retry("5", 1), "attempt.5"),
        issued("l4", Some("9"), &pending("10", StepCommand::CancelOccurrence, 0)),
    ];
    let state = events
        .iter()
        .try_fold(ReactorState::default(), trogon_decider::Evolve::evolve)
        .unwrap();
    let bytes = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded = <ReactorState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&bytes)).unwrap();
    assert_eq!(decoded, state);
}
