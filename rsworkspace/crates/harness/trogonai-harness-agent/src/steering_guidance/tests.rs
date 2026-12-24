use super::*;

#[test]
fn steering_guidance_wraps_each_update_for_the_model() {
    let mut suffix = Vec::new();
    append_steering_guidance(
        &mut suffix,
        &["focus on rendering".to_owned(), "run the test".to_owned()],
        ReviewOrigin::Root,
    );
    assert_eq!(suffix.len(), 2);
    assert!(suffix[0].content().expect("content").contains("focus on rendering"));
    assert!(suffix[1].content().expect("content").contains("run the test"));
}

struct Boundary {
    result: SteeringBoundaryResult,
}

impl SteeringBoundarySource for Boundary {
    fn take_steering_boundary(&mut self, _turn_id: u64, _kind: SteeringBoundaryKind) -> SteeringBoundaryResult {
        std::mem::replace(&mut self.result, SteeringBoundaryResult::None)
    }
}

#[test]
fn pending_steering_after_assistant_appends_guidance_at_a_model_boundary() {
    let mut suffix = Vec::new();
    let mut boundary = Boundary {
        result: SteeringBoundaryResult::ContinueTurn(vec!["next".to_owned()]),
    };
    assert!(append_pending_steering_after_assistant(
        &mut boundary,
        &mut suffix,
        1,
        "partial",
        None,
        ReviewOrigin::Root,
        SteeringBoundaryKind::Model,
    ));
    assert_eq!(suffix.len(), 2);
    assert_eq!(suffix[0].content(), Some("partial"));
    assert!(suffix[1].content().expect("content").contains("next"));
}

#[test]
fn immediate_steering_resets_recovery_to_a_clean_transport_state() {
    let mut diagnostic = Some(ModelFailureDiagnostic::new("provider unavailable"));
    let mut strategy = Some(Strategy::RetryRequest);
    let mut cause = FailureCause::RateLimited;
    let mut pacing = RetryPacing::Implicit {
        cause: FailureCause::RateLimited,
        attempt: 2,
        waited: std::time::Duration::from_secs(1),
    };
    let mut tool_evidence = ToolEvidence::Uncertain;

    reset_recovery_after_immediate_steering(
        &mut diagnostic,
        &mut strategy,
        &mut cause,
        &mut pacing,
        &mut tool_evidence,
    );

    assert!(diagnostic.is_none());
    assert!(strategy.is_none());
    assert_eq!(cause, FailureCause::TransportInterrupted);
    assert_eq!(pacing, RetryPacing::Idle);
    assert_eq!(tool_evidence, ToolEvidence::None);
}

#[test]
fn observe_steering_boundary_appends_guidance_and_reports_continued() {
    let mut suffix = Vec::new();
    let mut boundary = Boundary {
        result: SteeringBoundaryResult::ContinueTurn(vec!["narrow the scope".to_owned()]),
    };
    assert_eq!(
        observe_steering_boundary(
            &mut boundary,
            &mut suffix,
            1,
            ReviewOrigin::Root,
            SteeringBoundaryKind::Model,
        ),
        SteeringBoundaryAction::Continued
    );
    assert_eq!(suffix.len(), 1);
    assert!(suffix[0].content().expect("content").contains("narrow the scope"));
}

#[test]
fn observe_steering_boundary_reports_handoff_without_appending() {
    let mut suffix = Vec::new();
    let mut boundary = Boundary {
        result: SteeringBoundaryResult::Handoff,
    };
    assert_eq!(
        observe_steering_boundary(
            &mut boundary,
            &mut suffix,
            1,
            ReviewOrigin::Root,
            SteeringBoundaryKind::Model,
        ),
        SteeringBoundaryAction::Handoff
    );
    assert!(suffix.is_empty());
}
