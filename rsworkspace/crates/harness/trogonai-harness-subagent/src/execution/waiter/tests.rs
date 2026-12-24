use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Wake};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};

use super::*;

/// A timer whose sleep never comes back, so only a signal can end a wait.
struct SleepingTimer;

#[async_trait::async_trait]
impl Timer for SleepingTimer {
    async fn sleep(&self, _duration: Duration) {
        std::future::pending::<()>().await;
    }
}

/// A waker that counts how often it was woken.
#[derive(Default)]
struct CountingWaker {
    wakes: AtomicUsize,
}

impl CountingWaker {
    fn wakes(&self) -> usize {
        self.wakes.load(Ordering::SeqCst)
    }
}

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.wakes.fetch_add(1, Ordering::SeqCst);
    }
}

fn child(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a child id is a name")
}

fn expiring_timer() -> FixedTimer {
    FixedTimer::on(FixedClock::new())
}

#[test]
fn a_wait_nothing_signals_times_out() {
    let waiter = ChildWaiter::for_child(child("child-a"));

    let result = block_on(waiter.wait(&expiring_timer(), Duration::from_millis(1)));

    assert_eq!(result, ChildWaitResult::TimedOut);
    assert!(!waiter.is_signaled());
}

#[test]
fn a_signal_that_landed_before_the_wait_is_still_there() {
    let waiter = ChildWaiter::for_child(child("child-a"));

    waiter.signal();

    assert!(waiter.is_signaled());
    assert_eq!(
        block_on(waiter.wait(&expiring_timer(), Duration::from_millis(5))),
        ChildWaitResult::Signaled
    );
    assert_eq!(
        block_on(waiter.wait(&expiring_timer(), Duration::from_millis(5))),
        ChildWaitResult::Signaled,
        "a run that has ended stays ended"
    );
}

#[test]
fn signalling_one_child_leaves_another_waiting() {
    let watched = ChildWaiter::for_child(child("child-a"));
    let unrelated = ChildWaiter::for_child(child("child-b"));

    watched.signal();

    assert!(watched.is_signaled());
    assert!(!unrelated.is_signaled());
    assert_eq!(
        block_on(unrelated.wait(&expiring_timer(), Duration::from_millis(1))),
        ChildWaitResult::TimedOut
    );
}

#[test]
fn every_clone_of_a_waiter_is_the_same_signal() {
    let waiter = ChildWaiter::for_child(child("child-a"));
    let held_by_the_owner = waiter.clone();

    held_by_the_owner.signal();

    assert!(waiter.is_signaled());
    assert_eq!(waiter.child_id(), held_by_the_owner.child_id());
}

#[test]
fn a_wait_in_flight_is_woken_by_the_signal() {
    let counter = Arc::new(CountingWaker::default());
    let waker = Waker::from(Arc::clone(&counter));
    let mut context = Context::from_waker(&waker);
    let waiter = ChildWaiter::for_child(child("child-a"));
    let timer = SleepingTimer;
    let mut waiting = pin!(waiter.wait(&timer, Duration::from_secs(30)));

    assert!(waiting.as_mut().poll(&mut context).is_pending());
    assert_eq!(counter.wakes(), 0);

    waiter.signal();

    assert_eq!(counter.wakes(), 1, "the waiting task has to be told");
    assert_eq!(
        waiting.as_mut().poll(&mut context),
        Poll::Ready(ChildWaitResult::Signaled)
    );
}

#[test]
fn every_task_waiting_on_one_child_is_woken_by_its_signal() {
    let first_counter = Arc::new(CountingWaker::default());
    let second_counter = Arc::new(CountingWaker::default());
    let first_waker = Waker::from(Arc::clone(&first_counter));
    let second_waker = Waker::from(Arc::clone(&second_counter));
    let waiter = ChildWaiter::for_child(child("child-a"));
    let sibling = waiter.clone();
    let timer = SleepingTimer;
    let mut first = pin!(waiter.wait(&timer, Duration::from_secs(30)));
    let mut second = pin!(sibling.wait(&timer, Duration::from_secs(30)));

    assert!(first.as_mut().poll(&mut Context::from_waker(&first_waker)).is_pending());
    assert!(
        second
            .as_mut()
            .poll(&mut Context::from_waker(&second_waker))
            .is_pending()
    );

    waiter.signal();

    assert_eq!(first_counter.wakes(), 1);
    assert_eq!(
        second_counter.wakes(),
        1,
        "a second waiter must not lose its wake to the first"
    );
}

#[test]
fn signalling_a_child_reaches_its_waiters_and_leaves_other_children_alone() {
    let mut waiters = ChildWaiters::new();
    let waiting_on_a = ChildWaiter::for_child(child("child-a"));
    let waiting_on_b = ChildWaiter::for_child(child("child-b"));
    waiters.register(&waiting_on_a);
    waiters.register(&waiting_on_b);

    waiters.signal(Some(&child("child-a")));

    assert!(waiting_on_a.is_signaled());
    assert!(!waiting_on_b.is_signaled());
}

#[test]
fn signalling_nobody_in_particular_reaches_every_waiter() {
    let mut waiters = ChildWaiters::new();
    let waiting_on_a = ChildWaiter::for_child(child("child-a"));
    let waiting_on_b = ChildWaiter::for_child(child("child-b"));
    waiters.register(&waiting_on_a);
    waiters.register(&waiting_on_b);

    waiters.signal(None);

    assert!(waiting_on_a.is_signaled());
    assert!(waiting_on_b.is_signaled());
}

#[test]
fn registering_one_waiter_twice_registers_it_once() {
    let mut waiters = ChildWaiters::new();
    let waiter = ChildWaiter::for_child(child("child-a"));

    waiters.register(&waiter);
    waiters.register(&waiter);

    assert_eq!(waiters.len(), 1);
}

#[test]
fn a_clone_of_a_registered_waiter_is_already_registered() {
    let mut waiters = ChildWaiters::new();
    let waiter = ChildWaiter::for_child(child("child-a"));
    waiters.register(&waiter);

    waiters.register(&waiter.clone());

    assert_eq!(waiters.len(), 1);
}

#[test]
fn removing_a_waiter_stops_it_being_signalled() {
    let mut waiters = ChildWaiters::new();
    let waiter = ChildWaiter::for_child(child("child-a"));
    waiters.register(&waiter);

    assert!(waiters.remove(&waiter));
    assert!(!waiters.remove(&waiter));

    waiters.signal(None);
    assert!(!waiter.is_signaled());
    assert!(waiters.is_empty());
}

#[test]
fn registering_in_a_loop_without_unregistering_does_not_grow_the_list() {
    let mut waiters = ChildWaiters::new();
    for _ in 0..8 {
        let waiter = ChildWaiter::for_child(child("child-a"));
        waiters.register(&waiter);
        assert_eq!(waiters.len(), 1);
    }
}

#[test]
fn dropping_a_waiter_is_how_a_caller_stops_waiting() {
    let mut waiters = ChildWaiters::new();
    let staying = ChildWaiter::for_child(child("child-a"));
    waiters.register(&staying);
    {
        let leaving = ChildWaiter::for_child(child("child-a"));
        waiters.register(&leaving);
        assert_eq!(waiters.len(), 2);
    }

    waiters.signal(None);

    assert_eq!(waiters.len(), 1);
    assert!(staying.is_signaled());
}

#[test]
fn a_waiter_signalled_before_it_waits_finds_the_signal_waiting() {
    let mut waiters = ChildWaiters::new();
    let waiter = ChildWaiter::for_child(child("child-a"));
    waiters.register(&waiter);
    waiters.signal(Some(&child("child-a")));

    let result = block_on(waiter.wait(&expiring_timer(), Duration::from_secs(60)));

    assert_eq!(result, ChildWaitResult::Signaled);
}
