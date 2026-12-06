//! Unit tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Context;

use futures_util::task::noop_waker_ref;
use futures_util::{Stream, stream};
use trogonai_harness_contracts::provider::{ProviderAdmission, ProviderError, StreamEvent};
use wasmtime::Store;
use wasmtime::component::StreamReader;

use super::*;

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
        Poll::Ready(ProducerStep::Item(item))
            if matches!(&*item, Ok(wit::StreamEvent::Content(value)) if value == "three")
    ));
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
