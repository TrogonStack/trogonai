use super::*;

#[test]
fn continuation_requires_a_target_when_the_plan_is_recorded_or_restored() {
    let plan = ReactionPlanned {
        source_sequence: 1,
        has_more_targets: Some(true),
        ..Default::default()
    };
    let snapshot = TaskReactorStateSnapshot {
        pending: plan.clone().into(),
        ..Default::default()
    };
    assert!(TaskReactor::try_from(snapshot).is_err());
    assert!(
        TaskReactor::default()
            .evolve(&TaskReactorEvent {
                event: Some(plan.into())
            })
            .is_err()
    );
}
