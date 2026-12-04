use super::*;

#[test]
fn identified_steer_replays_and_binds_once() {
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    let operation = OperationId::new("turn").expect("id");
    let message = OperationId::new("r-message").expect("id");
    assert_eq!(
        steering.admit(operation.clone(), message.clone(), "focus".to_owned()),
        SteerAdmission::Queued { index: 1 }
    );
    let mut boundary = steering.boundary_source();
    assert!(matches!(
        boundary.take_steering_boundary(7, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::ContinueTurn(_)
    ));
    assert_eq!(
        steering.admit(operation, message, "focus".to_owned()),
        SteerAdmission::Replayed {
            index: 1,
            model_call_index: Some(1)
        }
    );
}

fn admit(steering: &SessionSteering, id: &str, text: &str) -> SteerAdmission {
    steering.admit(
        OperationId::new("turn").expect("id"),
        OperationId::new(id).expect("id"),
        text.to_owned(),
    )
}

#[test]
fn a_steer_while_the_model_replies_claims_that_call_once() {
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    let mut boundary = steering.boundary_source();
    assert_eq!(
        boundary.take_steering_boundary(7, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::None
    );
    let interrupt = boundary.open_model_call(7).expect("an open turn");
    assert!(!interrupt.is_claimed());

    admit(&steering, "first", "focus");
    assert!(interrupt.is_claimed());
    admit(&steering, "second", "and the docs");
    assert_eq!(
        boundary.take_steering_boundary(7, SteeringBoundaryKind::Cancelled),
        SteeringBoundaryResult::ContinueTurn(vec!["focus".to_owned(), "and the docs".to_owned()])
    );
    boundary.close_model_call();
    assert_eq!(
        boundary.take_steering_boundary(7, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::None
    );
    let receipts = steering.snapshot();
    assert!(
        receipts.iter().all(|receipt| receipt.model_call_index == Some(2)),
        "{receipts:?}"
    );

    let next = boundary.open_model_call(7).expect("an open turn");
    assert!(!next.is_claimed());
}

#[test]
fn a_steer_after_a_tool_call_is_announced_waits_for_the_next_model_boundary() {
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    let mut boundary = steering.boundary_source();
    let interrupt = boundary.open_model_call(7).expect("an open turn");
    boundary.tool_call_announced();

    admit(&steering, "first", "focus");
    assert!(!interrupt.is_claimed());
    boundary.close_model_call();
    admit(&steering, "second", "while tools run");
    assert!(!interrupt.is_claimed());
    assert_eq!(
        boundary.take_steering_boundary(7, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::ContinueTurn(vec!["focus".to_owned(), "while tools run".to_owned()])
    );
}

#[test]
fn a_closed_model_call_releases_an_interrupt_it_never_observed() {
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    let mut boundary = steering.boundary_source();
    let interrupt = boundary.open_model_call(7).expect("an open turn");
    boundary.close_model_call();

    admit(&steering, "first", "focus");
    assert!(!interrupt.is_claimed());
    assert_eq!(
        boundary.take_steering_boundary(7, SteeringBoundaryKind::Finalizing),
        SteeringBoundaryResult::ContinueTurn(vec!["focus".to_owned()])
    );
}

#[test]
fn a_model_call_opened_behind_a_waiting_steer_is_claimed_before_it_is_sent() {
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    admit(&steering, "first", "focus");
    let mut boundary = steering.boundary_source();

    let interrupt = boundary.open_model_call(7).expect("an open turn");

    assert!(interrupt.is_claimed());
    assert!(boundary.open_model_call(8).is_none());
}

#[test]
fn a_finished_turn_takes_no_interrupt() {
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    let mut boundary = steering.boundary_source();
    let interrupt = boundary.open_model_call(7).expect("an open turn");
    steering.finish(TurnId::new(7));

    assert_eq!(admit(&steering, "first", "focus"), SteerAdmission::NoActiveTurn);
    assert!(!interrupt.is_claimed());
}

#[test]
fn unplaced_steers_are_those_the_running_turn_has_not_bound() {
    let steering = SessionSteering::default();
    steering.begin(TurnId::new(7));
    admit(&steering, "one", "go on");
    let mut boundary = steering.boundary_source();
    boundary.take_steering_boundary(7, SteeringBoundaryKind::Model);
    admit(&steering, "two", "go on");
    admit(&steering, "three", "use tabs");
    assert_eq!(steering.unplaced(), ["go on", "use tabs"]);
    assert_eq!(steering.take_unplaced(), ["go on", "use tabs"]);
    assert!(steering.unplaced().is_empty(), "taken once");
}
