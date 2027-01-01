use super::*;

#[test]
fn continuation_requires_a_target_when_the_plan_is_recorded_or_restored() {
    let plan = ReactionPlanned {
        source_sequence: 1,
        has_more_targets: Some(true),
        ..Default::default()
    };
    assert!(React::new(plan.clone().into()).is_err());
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

#[test]
fn valid_plans_still_require_a_fresh_sequence_at_decision_time() {
    let plan = ReactionPlanned {
        source_sequence: 3,
        ..Default::default()
    };
    let state = TaskReactor::try_from(TaskReactorStateSnapshot {
        settled: 3,
        ..Default::default()
    })
    .unwrap();
    let command = React::new(plan.into()).unwrap();
    assert!(matches!(
        trogon_decider_testing::evaluate_decision(state, &command),
        Err(trogon_decider::DecisionError::Rejected(StaleReactionError))
    ));
}
