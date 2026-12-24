use super::byte_budget_tests::{capacity, inline_bytes, scalar_channel};
use super::*;

#[tokio::test]
async fn received_slots_release_registration_before_repeated_full_budget_reuse() {
    let budget = EventByteBudget::new(capacity(2 * inline_bytes::<()>()));
    let (sink, mut stream) = scalar_channel(budget.clone(), 2);
    let producer = sink.clone();
    let retirement = &sink.byte_admission.as_ref().expect("byte admission").retirement;
    for sequence in 0..128 {
        assert_eq!(producer.try_send(()).expect("refill channel").get(), sequence);
        assert_eq!(stream.recv().await.expect("receive slot").sequence.get(), sequence);
        assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
        let registry = retirement.lock().expect("retirement registry");
        assert_eq!(registry.slots.len(), 3);
        let empty = Weak::<ChargedSlot<()>>::new();
        assert!(registry.slots.iter().all(|entry| entry.ptr_eq(&empty)));
    }
    assert_eq!(producer.try_send(()).expect("first full-budget slot").get(), 128);
    assert_eq!(producer.try_send(()).expect("second full-budget slot").get(), 129);
    assert!(matches!(producer.try_send(()), Err(DeliveryError::Overflow(()))));
    drop(stream);
    let (replacement, replacement_stream) = scalar_channel(budget.clone(), 2);
    assert_eq!(replacement.try_send(()).expect("first recovered slot").get(), 0);
    assert_eq!(replacement.try_send(()).expect("second recovered slot").get(), 1);
    assert!(producer.cancellation().is_cancelled());
    drop(replacement_stream);
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
}

struct ReenterOnDrop {
    sink: Arc<Mutex<Option<EventSink<ReenterOnDrop>>>>,
    drops: Arc<AtomicUsize>,
    reenter: bool,
}

impl Drop for ReenterOnDrop {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::AcqRel);
        if self.reenter {
            let sink = self
                .sink
                .lock()
                .expect("test sink")
                .as_ref()
                .expect("sink installed")
                .clone();
            assert!(
                sink.byte_admission
                    .as_ref()
                    .expect("byte admission")
                    .retirement
                    .try_lock()
                    .is_ok(),
                "user values must be dropped outside the retirement lock"
            );
            let value = ReenterOnDrop {
                sink: Arc::clone(&self.sink),
                drops: Arc::clone(&self.drops),
                reenter: false,
            };
            let Err(DeliveryError::Cancelled(returned)) = sink.try_send(value) else {
                panic!("receiver Drop must cancel reentrant sends and return their values");
            };
            assert!(!returned.reenter);
            drop(returned);
        }
    }
}

#[test]
fn receiver_retirement_drops_values_outside_bookkeeping_and_preserves_refused_ownership() {
    let budget = EventByteBudget::new(capacity(2 * inline_bytes::<ReenterOnDrop>()));
    let (sink, stream) = byte_bounded_event_channel(
        capacity(2),
        budget.clone(),
        capacity(inline_bytes::<ReenterOnDrop>()),
        |_| Some(0),
    );
    let shared_sink = Arc::new(Mutex::new(Some(sink.clone())));
    let drops = Arc::new(AtomicUsize::new(0));
    let make_value = || ReenterOnDrop {
        sink: Arc::clone(&shared_sink),
        drops: Arc::clone(&drops),
        reenter: true,
    };
    assert_eq!(sink.try_send(make_value()).ok().expect("first slot").get(), 0);
    assert_eq!(sink.try_send(make_value()).ok().expect("second slot").get(), 1);
    let Err(DeliveryError::Overflow(refused)) = sink.try_send(make_value()) else {
        panic!("full channel must return the refused value");
    };
    assert_eq!(drops.load(Ordering::Acquire), 0);
    drop(stream);
    assert_eq!(drops.load(Ordering::Acquire), 4);
    assert_eq!(budget.0.retained.load(Ordering::Acquire), 0);
    drop(refused);
    assert_eq!(drops.load(Ordering::Acquire), 6);
    assert_eq!(sink.next_sequence.load(Ordering::Acquire), 2);
    shared_sink.lock().expect("test sink").take();
}
