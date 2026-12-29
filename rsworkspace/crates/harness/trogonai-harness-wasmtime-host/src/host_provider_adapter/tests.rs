//! Unit tests.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Context;

use futures_util::task::noop_waker_ref;
use futures_util::{Stream, stream};
use trogonai_harness_contracts::provider::{
    Delivery, NetworkFailure, NetworkFailureCause, ProviderAdmission, ProviderError, StreamEvent,
};
use trogonai_harness_gateway::primary_text_stream;
use wasmtime::Store;
use wasmtime::component::StreamReader;

use super::*;
use crate::provider_conversion::error_from_wit;

struct DropObserved {
    dropped: Arc<AtomicBool>,
}

impl Stream for DropObserved {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

impl Drop for DropObserved {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[test]
fn admission_is_consumed_exactly_once_and_respects_revocation() {
    let admission = HostProviderAdmission::default();
    assert!(admission.admit().is_ok());
    assert!(admission.was_admitted());
    assert!(admission.admit().is_err());

    let cancelled = HostProviderAdmission::default();
    cancelled.cancel();
    assert!(cancelled.admit().is_err());

    let stale = HostProviderAdmission::default();
    stale.mark_stale();
    assert!(stale.admit().is_err());
}

#[test]
fn producer_delivers_one_item_per_poll_and_keeps_midstream_errors_typed() {
    let native: EventStream = Box::pin(stream::iter([
        Ok(StreamEvent::Content("one".to_owned())),
        Err(ProviderError::Cancelled),
        Ok(StreamEvent::Content("three".to_owned())),
    ]));
    let mut producer = NativeEventProducer::new(native);
    let mut cx = Context::from_waker(noop_waker_ref());

    assert!(matches!(
        producer.poll_step(&mut cx, 1, false),
        Poll::Ready(ProducerStep::Item(item))
            if matches!(&*item, Ok(wit::StreamEvent::Content(value)) if value == "one")
    ));
    assert!(matches!(
        producer.poll_step(&mut cx, 1, false),
        Poll::Ready(ProducerStep::Item(item))
            if matches!(*item, Err(wit::ProviderError::Cancelled))
    ));
    assert!(matches!(
        producer.poll_step(&mut cx, 1, false),
        Poll::Ready(ProducerStep::End)
    ));
}

struct ThenSilent {
    events: VecDeque<Result<StreamEvent, ProviderError>>,
    dropped: Arc<AtomicBool>,
}

impl Stream for ThenSilent {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.events
            .pop_front()
            .map_or(Poll::Pending, |event| Poll::Ready(Some(event)))
    }
}

impl Drop for ThenSilent {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[test]
fn a_terminal_event_releases_the_native_stream_before_the_next_read() {
    let terminals = [
        Ok(StreamEvent::Finished(Box::default())),
        Err(ProviderError::Cancelled),
        Err(ProviderError::OutcomeUnknown("lost".to_owned())),
    ];
    for terminal in terminals {
        let dropped = Arc::new(AtomicBool::new(false));
        let native: EventStream = Box::pin(ThenSilent {
            events: [Ok(StreamEvent::Content("one".to_owned())), terminal].into(),
            dropped: Arc::clone(&dropped),
        });
        let mut producer = NativeEventProducer::new(native);
        let mut cx = Context::from_waker(noop_waker_ref());

        assert!(matches!(
            producer.poll_step(&mut cx, 1, false),
            Poll::Ready(ProducerStep::Item(_))
        ));
        assert!(!dropped.load(Ordering::SeqCst));
        assert!(matches!(
            producer.poll_step(&mut cx, 1, false),
            Poll::Ready(ProducerStep::Item(_))
        ));
        assert!(dropped.load(Ordering::SeqCst));
        assert!(matches!(
            producer.poll_step(&mut cx, 1, false),
            Poll::Ready(ProducerStep::End)
        ));
    }
}

#[test]
fn a_transport_failure_after_output_crosses_as_possibly_sent() {
    let unsent = || ProviderError::Transport {
        message: "no route".to_owned(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::ConnectivityLost,
            delivery: Delivery::DefinitelyUnsent,
        },
    };
    let failure = |events: Vec<Result<StreamEvent, ProviderError>>| {
        let mut producer = NativeEventProducer::new(Box::pin(stream::iter(events)));
        let mut cx = Context::from_waker(noop_waker_ref());
        loop {
            let Poll::Ready(ProducerStep::Item(item)) = producer.poll_step(&mut cx, 1, false) else {
                panic!("expected the failure");
            };
            if let Err(error) = *item {
                let ProviderError::Transport { failure, .. } = error_from_wit(error) else {
                    panic!("expected a transport failure");
                };
                return failure;
            }
        }
    };

    let before = failure(vec![Err(unsent())]);
    assert_eq!(before.delivery, Delivery::DefinitelyUnsent);
    assert_eq!(before.cause, NetworkFailureCause::ConnectivityLost);

    let after = failure(vec![Ok(StreamEvent::Content("one".to_owned())), Err(unsent())]);
    assert_eq!(after.delivery, Delivery::PossiblySent);
    assert_eq!(after.cause, NetworkFailureCause::TransportInterrupted);
}

#[test]
fn finish_drops_pending_native_stream_without_polling_or_buffering() {
    let dropped = Arc::new(AtomicBool::new(false));
    let native: EventStream = Box::pin(DropObserved {
        dropped: Arc::clone(&dropped),
    });
    let mut producer = NativeEventProducer::new(native);
    let mut cx = Context::from_waker(noop_waker_ref());

    assert!(matches!(
        producer.poll_step(&mut cx, 1, true),
        Poll::Ready(ProducerStep::Cancelled)
    ));
    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn wasmtime_reader_close_drops_the_native_provider_stream() {
    let dropped = Arc::new(AtomicBool::new(false));
    let native: EventStream = Box::pin(DropObserved {
        dropped: Arc::clone(&dropped),
    });
    let engine = crate::engine().expect("component engine");
    let mut store = Store::new(&engine, ());
    let mut reader = StreamReader::new(&mut store, NativeEventProducer::new(native)).expect("host stream reader");

    reader.close(&mut store).expect("close host stream");

    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn zero_capacity_read_does_not_consume_an_item() {
    let native: EventStream = Box::pin(stream::iter([Ok(StreamEvent::Content("one".to_owned()))]));
    let mut producer = NativeEventProducer::new(native);
    let mut cx = Context::from_waker(noop_waker_ref());

    assert!(matches!(
        producer.poll_step(&mut cx, 0, false),
        Poll::Ready(ProducerStep::Readiness)
    ));
    assert!(matches!(
        producer.poll_step(&mut cx, 1, false),
        Poll::Ready(ProducerStep::Item(item))
            if matches!(&*item, Ok(wit::StreamEvent::Content(value)) if value == "one")
    ));
}

#[test]
fn managed_text_reaches_wit_only_as_deltas_and_a_confirmed_completion() {
    let failed = r#"{"type":"response.failed","response":{"error":{"message":"upstream-only"}}}"#;
    let completed = r#"{"type":"response.completed","response":{"id":"upstream-only","status":"completed","usage":{"output_tokens":2}}}"#;
    let excess_usage =
        r#"{"type":"response.completed","response":{"status":"completed","usage":{"output_tokens":4097}}}"#;
    let excess_text =
        serde_json::json!({"type":"response.output_text.delta","delta":"x".repeat(64 * 1024 - 1)}).to_string();
    for (terminal, complete) in [
        (None, false),
        (Some(failed), false),
        (Some(excess_usage), false),
        (Some(excess_text.as_str()), false),
        (Some(completed), true),
    ] {
        let mut wire = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n".to_owned();
        if let Some(terminal) = terminal {
            wire.push_str("data: ");
            wire.push_str(terminal);
            wire.push_str("\n\n");
        }
        let body = Box::pin(stream::iter([Ok(bytes::Bytes::from(wire))]));
        let mut producer = NativeEventProducer::new(primary_text_stream(body, "pinned"));
        let mut cx = Context::from_waker(noop_waker_ref());
        assert!(matches!(
            producer.poll_step(&mut cx, 1, false),
            Poll::Ready(ProducerStep::Item(item))
                if matches!(&*item, Ok(wit::StreamEvent::Content(text)) if text == "hi")
        ));
        let Poll::Ready(ProducerStep::Item(item)) = producer.poll_step(&mut cx, 1, false) else {
            panic!("expected the terminal outcome");
        };
        match *item {
            Ok(wit::StreamEvent::Finished(done)) if complete => {
                assert_eq!(done.content.as_deref(), Some("hi"));
                assert_eq!(done.usage.output_tokens, Some(2));
                assert!(done.tool_calls.is_empty());
                assert!(done.generation_id.is_none());
                assert!(done.provider_state_json.is_none());
            }
            Err(error) if !complete => {
                assert!(matches!(
                    &error,
                    wit::ProviderError::Malformed(message) if message == ProviderError::WIT_OUTCOME_UNKNOWN
                ));
                let restored = error_from_wit(error);
                assert!(matches!(restored, ProviderError::OutcomeUnknown(_)));
                assert!(!restored.is_retryable());
            }
            _ => panic!("unexpected managed terminal outcome"),
        }
        assert!(matches!(
            producer.poll_step(&mut cx, 1, false),
            Poll::Ready(ProducerStep::End)
        ));
    }
}
