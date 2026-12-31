use trogon_decider::{evaluate_decision, testing::TestCase};

use super::*;

const FIRST: [u8; 32] = [1; 32];
const SECOND: [u8; 32] = [2; 32];

fn receipt(fingerprint: [u8; 32], threads: &[&str]) -> TaskPlanRecorded {
    TaskPlanRecorded {
        actor: "planner".to_owned(),
        key: "release".to_owned(),
        fingerprint: fingerprint.to_vec(),
        threads: threads.iter().map(|thread| (*thread).to_owned()).collect(),
    }
}

fn recorded(fingerprint: [u8; 32], threads: &[&str]) -> TaskPlanEvent {
    TaskPlanEvent {
        event: Some(receipt(fingerprint, threads).into()),
    }
}

fn record(fingerprint: [u8; 32], threads: &[&str]) -> RecordTaskPlan {
    RecordTaskPlan::new(receipt(fingerprint, threads))
}

#[test]
fn the_plan_id_is_deterministic_and_separates_actor_from_key() {
    assert_eq!(plan_id("planner", "release"), plan_id("planner", "release"));
    assert_ne!(plan_id("planner", "release"), plan_id("planner", "hotfix"));
    assert_ne!(plan_id("planner", "release"), plan_id("other", "release"));
    assert_ne!(plan_id("ab", "c"), plan_id("a", "bc"));
    let id = plan_id("planner", "release");
    assert_eq!(id.len(), 64);
    assert!(id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
}

#[test]
fn the_first_plan_records_its_receipt() {
    let (state, events) = evaluate_decision(TaskPlanState::default(), &record(FIRST, &["thr_a", "thr_b"])).unwrap();

    assert_eq!(events.into_vec(), vec![recorded(FIRST, &["thr_a", "thr_b"])]);
    assert_eq!(state.recorded(), Some(&receipt(FIRST, &["thr_a", "thr_b"])));
}

#[test]
fn the_same_fingerprint_returns_the_recorded_threads() {
    TestCase::<RecordTaskPlan>::new()
        .given([recorded(FIRST, &["thr_a", "thr_b"])])
        .when(record(FIRST, &["thr_c", "thr_d"]))
        .then_terminal(receipt(FIRST, &["thr_a", "thr_b"]));
    assert_eq!(
        record(FIRST, &["thr_c", "thr_d"])
            .resolve(receipt(FIRST, &["thr_a", "thr_b"]))
            .unwrap(),
        ["thr_a", "thr_b"]
    );
}

#[test]
fn a_different_fingerprint_is_a_key_conflict() {
    TestCase::<RecordTaskPlan>::new()
        .given([recorded(FIRST, &["thr_a"])])
        .when(record(SECOND, &["thr_a"]))
        .then_terminal(receipt(FIRST, &["thr_a"]));
    assert_eq!(
        record(SECOND, &["thr_a"]).resolve(receipt(FIRST, &["thr_a"])),
        Err(PlanError::KeyConflict)
    );
}

#[test]
fn a_receipt_without_threads_or_with_duplicates_is_refused() {
    TestCase::<RecordTaskPlan>::new()
        .given(Vec::<TaskPlanEvent>::new())
        .when(record(FIRST, &[]))
        .then_error(PlanError::Invalid);
    TestCase::<RecordTaskPlan>::new()
        .given(Vec::<TaskPlanEvent>::new())
        .when(record(FIRST, &["thr_a", "thr_a"]))
        .then_error(PlanError::Invalid);
    TestCase::<RecordTaskPlan>::new()
        .given(Vec::<TaskPlanEvent>::new())
        .when(RecordTaskPlan::new(TaskPlanRecorded {
            fingerprint: vec![1; 16],
            ..receipt(FIRST, &["thr_a"])
        }))
        .then_error(PlanError::Invalid);
}

#[test]
fn a_command_addressed_to_another_stream_is_refused() {
    TestCase::<RecordTaskPlan>::new()
        .given(Vec::<TaskPlanEvent>::new())
        .when(RecordTaskPlan {
            plan_id: plan_id("planner", "other"),
            ..record(FIRST, &["thr_a"])
        })
        .then_error(PlanError::Invalid);
}

#[test]
fn a_second_recorded_event_is_not_a_valid_history() {
    assert_eq!(
        TaskPlanState::default()
            .evolve(&recorded(FIRST, &["thr_a"]))
            .unwrap()
            .evolve(&recorded(FIRST, &["thr_a"]))
            .unwrap_err(),
        PlanError::Invalid
    );
    assert_eq!(
        TaskPlanState::default().evolve(&TaskPlanEvent::default()).unwrap_err(),
        PlanError::Invalid
    );
}

#[test]
fn malformed_receipt_cannot_become_a_terminal_outcome() {
    let snapshot = TaskPlanStateSnapshot {
        recorded: receipt(FIRST, &[]).into(),
    };
    assert_eq!(TaskPlanState::try_from(snapshot), Err(PlanError::Invalid));
    assert_eq!(
        TaskPlanState::default().evolve(&recorded(FIRST, &[])),
        Err(PlanError::Invalid)
    );
}
