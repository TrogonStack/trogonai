//! MCP broker event delivery and freshness regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroUsize;

use trogonai_harness_wasmtime_host::mcp_events::{
    AnswerError, BoundedEventStream, BrokerEpoch, BrokerEvent, CatalogKind, Change, ChangeEvent, DeliveryError,
    OperationEvent, OperationIdentity, PendingAnswer, RequestIdentity, ServerIdentity, event_channel,
};

fn operation() -> OperationIdentity {
    OperationIdentity {
        server: ServerIdentity::new("docs"),
        request: RequestIdentity::new(41),
    }
}

fn epoch() -> BrokerEpoch {
    BrokerEpoch {
        runtime: 1,
        connection: 2,
        client: 3,
        catalog: 4,
        request: 5,
        authentication: 6,
    }
}

fn event(value: OperationEvent) -> BrokerEvent<OperationEvent> {
    BrokerEvent {
        operation: operation(),
        epoch: epoch(),
        value,
    }
}

#[test]
fn delivery_is_fifo_and_host_sequenced() {
    let mut stream = BoundedEventStream::new(NonZeroUsize::new(3).expect("non-zero"));

    assert_eq!(stream.push(event(OperationEvent::InputRequired)).unwrap().get(), 0);
    assert_eq!(stream.push(event(OperationEvent::InputProgress)).unwrap().get(), 1);
    assert_eq!(stream.push(event(OperationEvent::Completed)).unwrap().get(), 2);

    for expected in 0..3 {
        assert_eq!(stream.pop().expect("event").sequence.get(), expected);
    }
}

#[test]
fn overflow_returns_the_interactive_event_without_dropping_queued_work() {
    let mut stream = BoundedEventStream::new(NonZeroUsize::new(1).expect("non-zero"));
    stream.push(event(OperationEvent::InputRequired)).unwrap();

    let rejected = event(OperationEvent::UrlCompletion);
    assert_eq!(stream.push(rejected.clone()), Err(DeliveryError::Overflow(rejected)));
    assert_eq!(
        stream.pop().expect("original event").value.value,
        OperationEvent::InputRequired
    );
}

#[test]
fn dropping_the_stream_cancels_the_native_operation_lifetime() {
    let stream = BoundedEventStream::<BrokerEvent<OperationEvent>>::new(NonZeroUsize::new(1).expect("non-zero"));
    let cancellation = stream.cancellation();
    assert!(!cancellation.is_cancelled());

    drop(stream);

    assert!(cancellation.is_cancelled());
}

#[test]
fn pending_answers_are_single_use_and_bound_to_request_identity() {
    let stream = BoundedEventStream::<BrokerEvent<OperationEvent>>::new(NonZeroUsize::new(1).expect("non-zero"));
    let mut pending = PendingAnswer::new(operation(), epoch(), stream.cancellation());

    let other = OperationIdentity {
        server: ServerIdentity::new("docs"),
        request: RequestIdentity::new(42),
    };
    assert_eq!(pending.accept(&other, epoch()), Err(AnswerError::Conflict));
    assert_eq!(pending.accept(&operation(), epoch()), Ok(()));
    assert_eq!(pending.accept(&operation(), epoch()), Err(AnswerError::Conflict));
}

#[test]
fn every_native_epoch_change_makes_a_pending_answer_stale() {
    let base = epoch();
    let changed = [
        BrokerEpoch { runtime: 9, ..base },
        BrokerEpoch { connection: 9, ..base },
        BrokerEpoch { client: 9, ..base },
        BrokerEpoch { catalog: 9, ..base },
        BrokerEpoch { request: 9, ..base },
        BrokerEpoch {
            authentication: 9,
            ..base
        },
    ];

    for current in changed {
        let stream = BoundedEventStream::<BrokerEvent<OperationEvent>>::new(NonZeroUsize::new(1).expect("non-zero"));
        let mut pending = PendingAnswer::new(operation(), base, stream.cancellation());
        assert_eq!(pending.accept(&operation(), current), Err(AnswerError::Stale));
    }
}

#[test]
fn cancellation_wins_over_a_matching_epoch() {
    let stream = BoundedEventStream::<BrokerEvent<OperationEvent>>::new(NonZeroUsize::new(1).expect("non-zero"));
    let mut pending = PendingAnswer::new(operation(), epoch(), stream.cancellation());

    drop(stream);

    assert_eq!(pending.accept(&operation(), epoch()), Err(AnswerError::Cancelled));
}

#[test]
fn native_progress_and_invalidations_map_to_closed_event_variants() {
    let progress = trogonai_harness_mcp::Progress {
        progress: 2.0,
        total: Some(5.0),
        message: Some("loading".to_owned()),
    };
    assert_eq!(
        OperationEvent::from(&progress),
        OperationEvent::Progress {
            completed: 2.0,
            total: Some(5.0),
            message: Some("loading".to_owned()),
        }
    );
    assert_eq!(
        CatalogKind::from(trogonai_harness_mcp::tool_subscription::FeatureInvalidation::ResourceRead),
        CatalogKind::Resources
    );
}

#[tokio::test]
async fn message_passing_channel_is_bounded_ordered_and_cancelled_on_stream_drop() {
    let (sink, mut stream) = event_channel(NonZeroUsize::new(2).expect("non-zero"));

    assert_eq!(sink.try_send("discover").expect("first event").get(), 0);
    assert_eq!(sink.try_send("catalog").expect("second event").get(), 1);
    assert_eq!(
        sink.try_send("elicitation"),
        Err(DeliveryError::Overflow("elicitation"))
    );
    assert_eq!(stream.recv().await.expect("first").value, "discover");
    assert_eq!(stream.recv().await.expect("second").value, "catalog");

    let cancellation = sink.cancellation();
    drop(stream);

    assert!(cancellation.is_cancelled());
    assert_eq!(
        sink.try_send("late completion"),
        Err(DeliveryError::Cancelled("late completion"))
    );
}

#[test]
fn dropping_an_unanswered_question_cancels_but_dropping_an_answered_one_does_not() {
    let (sink, stream) = event_channel::<OperationEvent>(NonZeroUsize::new(1).expect("non-zero"));
    let cancellation = sink.cancellation();
    let pending = PendingAnswer::new(operation(), epoch(), cancellation.clone());

    drop(pending);

    assert!(cancellation.is_cancelled());
    drop(stream);

    let (sink, stream) = event_channel::<OperationEvent>(NonZeroUsize::new(1).expect("non-zero"));
    let cancellation = sink.cancellation();
    let mut pending = PendingAnswer::new(operation(), epoch(), cancellation.clone());
    pending.accept(&operation(), epoch()).expect("current answer");

    drop(pending);

    assert!(!cancellation.is_cancelled());
    drop(stream);
}

#[tokio::test]
async fn resource_connection_and_revocation_changes_keep_their_typed_order() {
    let (sink, mut stream) = event_channel(NonZeroUsize::new(3).expect("non-zero"));
    for value in [
        Change::ResourceUpdated("file:///guide".to_owned()),
        Change::ConnectionLost,
        Change::Revoked,
    ] {
        sink.try_send(ChangeEvent {
            server: ServerIdentity::new("docs"),
            epoch: epoch(),
            value,
        })
        .expect("bounded change");
    }

    assert!(matches!(
        stream.recv().await.expect("resource update").value.value,
        Change::ResourceUpdated(uri) if uri == "file:///guide"
    ));
    assert!(matches!(
        stream.recv().await.expect("connection loss").value.value,
        Change::ConnectionLost
    ));
    assert!(matches!(
        stream.recv().await.expect("revocation").value.value,
        Change::Revoked
    ));
}
