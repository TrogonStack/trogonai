use std::num::NonZeroU64;
use std::path::Path;

use crate::request::ListFilters;

use super::*;

fn correlation(value: u64) -> CorrelationId {
    CorrelationId::new(NonZeroU64::new(value).expect("a nonzero exchange id"))
}

fn intent(value: u64) -> Intent {
    Intent {
        correlation_id: correlation(value),
        caller_cancel: None,
        request: ActionRequest::List(ListFilters {
            task_id: None,
            workspace_root: None,
            lifecycle: None,
            backend: None,
            owner_authority: None,
        }),
    }
}

fn completion(value: u64, kind: CompletionKind) -> Completion {
    Completion {
        kind,
        correlation_id: Some(correlation(value)),
        incompatibility: None,
        missing_capabilities: ProtocolCapabilities::default(),
        frame: None,
    }
}

#[test]
fn a_queue_admits_up_to_its_capacity_and_then_refuses() {
    let mut queue = Queue::default();
    for value in 1..=QUEUE_CAPACITY as u64 {
        queue.admit(intent(value), RunState::Running).expect("room remains");
    }

    let error = queue
        .admit(intent(QUEUE_CAPACITY as u64 + 1), RunState::Running)
        .expect_err("the queue is at capacity");
    assert_eq!(error, AdmissionError::QueueFull);
}

#[test]
fn a_stopping_queue_refuses_even_with_room() {
    let mut queue = Queue::default();

    let error = queue
        .admit(intent(1), RunState::Stopping)
        .expect_err("the queue is stopping");
    assert_eq!(error, AdmissionError::RuntimeStopping);
}

#[test]
fn a_queue_takes_in_first_in_first_out_order() {
    let mut queue = Queue::default();
    queue.admit(intent(1), RunState::Running).expect("admits");
    queue.admit(intent(2), RunState::Running).expect("admits");

    assert_eq!(queue.take().map(|intent| intent.correlation_id), Some(correlation(1)));
    assert_eq!(queue.take().map(|intent| intent.correlation_id), Some(correlation(2)));
    assert!(queue.take().is_none());
}

#[test]
fn cancelling_a_queued_request_removes_only_that_one() {
    let mut queue = Queue::default();
    queue.admit(intent(1), RunState::Running).expect("admits");
    queue.admit(intent(2), RunState::Running).expect("admits");
    queue.admit(intent(3), RunState::Running).expect("admits");

    let cancelled = queue.cancel(correlation(2)).expect("it was queued");
    assert_eq!(cancelled.correlation_id, correlation(2));
    assert!(queue.cancel(correlation(2)).is_none());

    assert_eq!(queue.take().map(|intent| intent.correlation_id), Some(correlation(1)));
    assert_eq!(queue.take().map(|intent| intent.correlation_id), Some(correlation(3)));
}

#[test]
fn a_completion_sink_takes_in_first_in_first_out_order() {
    let mut sink = CompletionSink::default();
    sink.push(completion(1, CompletionKind::Response));
    sink.push(completion(2, CompletionKind::Response));

    assert_eq!(sink.take().and_then(|c| c.correlation_id), Some(correlation(1)));
    assert_eq!(sink.take().and_then(|c| c.correlation_id), Some(correlation(2)));
    assert_eq!(sink.take(), None);
}

#[test]
fn a_completion_sink_gives_up_only_the_one_asked_for() {
    let mut sink = CompletionSink::default();
    sink.push(completion(1, CompletionKind::Response));
    sink.push(completion(2, CompletionKind::Cancelled));
    sink.push(completion(3, CompletionKind::Response));

    let taken = sink.take_for_correlation(correlation(2)).expect("it was there");
    assert_eq!(taken.kind, CompletionKind::Cancelled);
    assert_eq!(sink.take_for_correlation(correlation(2)), None);

    assert_eq!(sink.take().and_then(|c| c.correlation_id), Some(correlation(1)));
    assert_eq!(sink.take().and_then(|c| c.correlation_id), Some(correlation(3)));
}

mod connect_tests;

mod runtime_tests;
