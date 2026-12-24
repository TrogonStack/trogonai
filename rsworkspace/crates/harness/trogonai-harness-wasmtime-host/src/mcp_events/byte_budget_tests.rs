//! Unit tests.

use super::*;
use std::future::Future;
use std::task::{Context, Wake, Waker};

pub(super) fn capacity(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("non-zero test capacity")
}

pub(super) fn inline_bytes<T>() -> usize {
    std::mem::size_of::<QueuedEvent<T>>()
        + std::mem::size_of::<Mutex<Option<ChargedEvent<T>>>>()
        + std::mem::size_of::<Weak<Mutex<Option<ChargedEvent<T>>>>>()
}

pub(super) fn scalar_channel(budget: EventByteBudget, count: usize) -> (EventSink<()>, EventStream<()>) {
    byte_bounded_event_channel(capacity(count), budget, capacity(inline_bytes::<()>()), |_| Some(0))
}

#[tokio::test]
async fn inline_envelopes_are_charged_until_read_or_receiver_drop() {
    let budget = EventByteBudget::new(capacity(2 * inline_bytes::<()>()));
    let (first, mut first_stream) = scalar_channel(budget.clone(), 8);
    let (second, second_stream) = scalar_channel(budget.clone(), 8);
    assert_eq!(first.try_send(()).expect("first inline slot").get(), 0);
    assert_eq!(first.try_send(()).expect("second inline slot").get(), 1);
    assert!(matches!(second.try_send(()), Err(DeliveryError::Overflow(()))));
    let received = first_stream.recv().await.expect("queued scalar");
    assert_eq!(received.sequence.get(), 0);
    assert_eq!(second.try_send(()).expect("read refunds slot").get(), 0);
    first.cancellation().cancel();
    assert!(matches!(second.try_send(()), Err(DeliveryError::Overflow(()))));
    drop(first_stream);
    assert_eq!(second.try_send(()).expect("drop refunds retained slot").get(), 1);
    drop(second_stream);
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn count_refusal_preserves_bytes_and_sequence_for_other_streams() {
    let budget = EventByteBudget::new(capacity(3 * inline_bytes::<()>()));
    let (first, mut first_stream) = scalar_channel(budget.clone(), 1);
    let (second, second_stream) = scalar_channel(budget.clone(), 4);
    assert!(first.try_send(()).is_ok());
    assert!(matches!(first.try_send(()), Err(DeliveryError::Overflow(()))));
    assert_eq!(second.try_send(()).expect("second slot").get(), 0);
    assert_eq!(second.try_send(()).expect("third slot").get(), 1);
    assert!(matches!(second.try_send(()), Err(DeliveryError::Overflow(()))));
    assert!(first_stream.recv().await.is_some());
    assert_eq!(first.try_send(()).expect("count refusal kept sequence").get(), 1);
    drop(first_stream);
    drop(second_stream);
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
}

#[test]
fn sequence_exhaustion_and_unmeasurable_events_return_all_credit() {
    let budget = EventByteBudget::new(capacity(inline_bytes::<()>()));
    let (exhausted, exhausted_stream) = scalar_channel(budget.clone(), 1);
    exhausted.next_sequence.store(u64::MAX, Ordering::Release);
    assert!(matches!(
        exhausted.try_send(()),
        Err(DeliveryError::SequenceExhausted(()))
    ));
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
    let (unmeasurable, unmeasurable_stream) =
        byte_bounded_event_channel(capacity(2), budget.clone(), capacity(inline_bytes::<()>()), |_| None);
    assert!(matches!(unmeasurable.try_send(()), Err(DeliveryError::Overflow(()))));
    assert_eq!(unmeasurable.next_sequence.load(Ordering::Acquire), 0);
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
    let (too_small, too_small_stream) =
        byte_bounded_event_channel(capacity(2), budget.clone(), capacity(inline_bytes::<()>() - 1), |_| {
            Some(0)
        });
    assert!(matches!(too_small.try_send(()), Err(DeliveryError::Overflow(()))));
    let (accepted, accepted_stream) = scalar_channel(budget.clone(), 1);
    assert_eq!(
        accepted.try_send(()).expect("all refused reservations returned").get(),
        0
    );
    drop((exhausted_stream, unmeasurable_stream, too_small_stream, accepted_stream));
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
}

struct DropReceiverOnWake {
    stream: Mutex<Option<EventStream<()>>>,
    sink: EventSink<()>,
    reentered: AtomicBool,
}

impl Wake for DropReceiverOnWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let stream = self
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(stream) = stream {
            let accepted = self.sink.try_send(()).is_ok();
            self.reentered.store(accepted, Ordering::Release);
            drop(stream);
        }
    }
}

#[test]
fn synchronous_wake_can_reenter_send_and_drop_receiver_without_retaining_bytes() {
    let budget = EventByteBudget::new(capacity(4 * inline_bytes::<()>()));
    let (sink, mut stream) = scalar_channel(budget.clone(), 4);
    let on_wake = Arc::new(DropReceiverOnWake {
        stream: Mutex::new(None),
        sink: sink.clone(),
        reentered: AtomicBool::new(false),
    });
    let waker = Waker::from(Arc::clone(&on_wake));
    let mut context = Context::from_waker(&waker);
    {
        let mut receive = std::pin::pin!(stream.recv());
        assert!(receive.as_mut().poll(&mut context).is_pending());
    }
    *on_wake.stream.lock().expect("test stream slot") = Some(stream);
    assert_eq!(sink.try_send(()).expect("initial event accepted").get(), 0);
    assert!(on_wake.reentered.load(Ordering::Acquire));
    assert!(sink.cancellation().is_cancelled());
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
    assert!(matches!(sink.try_send(()), Err(DeliveryError::Cancelled(()))));
}

#[test]
fn concurrent_receiver_drop_reclaims_bytes_with_senders_still_alive() {
    for _ in 0..32 {
        let budget = EventByteBudget::new(capacity(16 * inline_bytes::<()>()));
        let (sink, stream) = scalar_channel(budget.clone(), 16);
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let producers: Vec<_> = (0..2).map(|_| sink.clone()).collect();
        std::thread::scope(|scope| {
            for producer in &producers {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..32 {
                        let _ = producer.try_send(());
                    }
                });
            }
            barrier.wait();
            drop(stream);
        });
        assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
        assert!(producers.iter().all(|producer| producer.cancellation().is_cancelled()));
    }
}
