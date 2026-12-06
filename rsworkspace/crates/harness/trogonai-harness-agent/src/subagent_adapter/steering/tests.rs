use trogonai_harness_tooling::subagent_label::SteeringDelivery;

use super::*;
use crate::subagent_adapter::CHILD_TURN_ID;

fn parts() -> (Rc<RefCell<WorkerRuntime>>, Arc<Tracer>, ChildSteering) {
    let worker = Rc::new(RefCell::new(WorkerRuntime::new()));
    let tracer = Arc::new(Tracer::disabled());
    let steering = ChildSteering::new(
        Rc::clone(&worker),
        Arc::clone(&tracer),
        ModelId::new("rust-model").expect("a model id"),
        PermissionMode::Yolo,
    );
    (worker, tracer, steering)
}

#[test]
fn steering_is_refused_until_the_child_turn_is_processing() {
    let (worker, _tracer, steering) = parts();
    let receipt = SteeringReceipt::new();

    assert!(!steering.admit_active_steering("too early", receipt.clone()));

    assert!(worker.borrow_mut().begin_direct_processing(CHILD_TURN_ID));
    assert!(steering.admit_active_steering("in time", receipt));
}

#[test]
fn queued_steering_joins_the_turn_at_its_next_model_boundary() {
    let (worker, tracer, steering) = parts();
    let receipt = SteeringReceipt::new();
    assert!(worker.borrow_mut().begin_direct_processing(CHILD_TURN_ID));
    assert!(steering.admit_active_steering("check retries", receipt.clone()));
    assert_eq!(receipt.load(), SteeringDelivery::Queued);

    let mut boundary = ChildSteeringBoundary::new(worker, tracer);
    assert_eq!(
        boundary.take_steering_boundary(CHILD_TURN_ID.get(), SteeringBoundaryKind::Model),
        SteeringBoundaryResult::ContinueTurn(vec!["check retries".to_owned()])
    );
    assert_eq!(receipt.load(), SteeringDelivery::Applied);
}

#[test]
fn steering_the_turn_never_reached_is_not_applied_when_the_worker_goes_away() {
    let (worker, tracer, steering) = parts();
    let receipt = SteeringReceipt::new();
    assert!(worker.borrow_mut().begin_direct_processing(CHILD_TURN_ID));
    assert!(steering.admit_active_steering("too late", receipt.clone()));

    worker.borrow_mut().finish_processing(&tracer);
    assert_eq!(receipt.load(), SteeringDelivery::Queued);
    drop(steering);
    drop(worker);

    assert_eq!(receipt.load(), SteeringDelivery::NotApplied);
}
