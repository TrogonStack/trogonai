use trogonai_harness_types::{StepId, TurnId, TurnPhase};

use super::*;

fn a_phase_update() -> TurnPhaseUpdate {
    TurnPhaseUpdate {
        turn_id: TurnId::new(1),
        step_id: StepId::new(1),
        phase: TurnPhase::Running,
    }
}

#[test]
fn a_batch_from_a_quiet_turn_says_nothing_at_all() {
    assert!(WorkerEventBatch::default().is_empty());
}

#[test]
fn a_cancelled_turn_with_no_events_is_still_worth_reporting() {
    let batch = WorkerEventBatch::new(Vec::new()).cancelled();

    assert!(!batch.is_empty());
    assert!(batch.cancel_requested);
}

#[test]
fn events_come_out_in_the_order_they_went_in() {
    let batch = WorkerEventBatch::new(vec![
        WorkerEvent::TurnPhaseUpdate(a_phase_update()),
        WorkerEvent::ApiStatusText("waiting".to_owned()),
        WorkerEvent::ClearRouteRecoveryStatus,
    ]);

    assert_eq!(batch.events.len(), 3);
    assert!(matches!(batch.events[0], WorkerEvent::TurnPhaseUpdate(_)));
    let WorkerEvent::ApiStatusText(status) = &batch.events[1] else {
        panic!("the second event is the one that was pushed second");
    };
    assert_eq!(status, "waiting");
    assert!(matches!(batch.events[2], WorkerEvent::ClearRouteRecoveryStatus));
    assert!(!batch.is_empty());
}
