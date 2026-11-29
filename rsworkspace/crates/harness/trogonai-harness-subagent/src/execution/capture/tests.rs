use trogonai_harness_types::WorkId;

use super::*;

#[test]
fn an_open_turn_flushes_a_checkpoint_for_a_different_work_id() {
    let prior = WorkId::new("work-old").expect("work id");
    let active = WorkId::new("work-new").expect("work id");
    assert_eq!(
        active_recovery_checkpoint_decision(true, true, Some(&prior), Some(&active)),
        Ok(ActiveRecoveryCheckpointDecision::FlushPriorWork)
    );
}

#[test]
fn an_open_turn_resumes_when_the_checkpoint_matches_active_work() {
    let work = WorkId::new("r-work").expect("work id");
    assert_eq!(
        active_recovery_checkpoint_decision(true, true, Some(&work), Some(&work)),
        Ok(ActiveRecoveryCheckpointDecision::Resume)
    );
}

#[test]
fn a_closed_turn_resumes_without_comparing_work_ids() {
    assert_eq!(
        active_recovery_checkpoint_decision(true, false, None, None),
        Ok(ActiveRecoveryCheckpointDecision::Resume)
    );
}
