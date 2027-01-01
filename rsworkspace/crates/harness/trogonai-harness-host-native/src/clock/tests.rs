use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Waker;

use super::*;
use futures_util::future::{Either, select};

#[test]
fn monotonic_time_never_runs_backwards_across_two_readings() {
    let clock = SystemClock::new();
    let first = clock.elapsed();
    let second = clock.elapsed();
    assert!(second >= first);
}

#[test]
fn wall_clock_time_is_the_platforms_own() {
    let clock = SystemClock::new();
    let before = SystemTime::now();
    let reading = clock.now();
    assert!(reading >= before);
}

#[test]
fn a_timer_asked_for_no_time_at_all_still_returns() {
    futures_executor::block_on(BlockingTimer.sleep(Duration::ZERO));
}

#[test]
fn a_deadline_beyond_the_native_clock_range_can_still_be_dropped() {
    let mut wait = BlockingTimer.sleep(Duration::MAX);
    assert!(wait.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
    drop(wait);
    futures_executor::block_on(BlockingTimer.sleep(Duration::ZERO));
}

#[test]
fn a_timer_waits_at_least_as_long_as_it_was_asked_to() {
    let clock = SystemClock::new();
    let before = clock.elapsed();
    futures_executor::block_on(BlockingTimer.sleep(Duration::from_millis(5)));
    assert!(clock.elapsed() - before >= Duration::from_millis(5));
}

#[test]
fn a_timer_yields_before_blocking_the_calling_thread() {
    let timer = BlockingTimer;
    let mut sleep = Box::pin(timer.sleep(Duration::from_secs(60)));
    let mut context = Context::from_waker(Waker::noop());

    assert_eq!(sleep.as_mut().poll(&mut context), Poll::Pending);
}

/// The shape every deadline-bound request in this tree is written in:
/// `select(operation, timer.sleep(deadline))`, where the operation is
/// waiting on a thread rather than on the poll itself. `HostOAuthTransport`
/// races exactly this way, and a timer that sleeps its whole duration in
/// one call makes that race unwinnable: the answer arrives on time and
/// nothing is left running to collect it, so every OAuth request is
/// reported as having timed out and `trogonai-agent login` can never finish.
#[test]
fn an_answer_that_arrives_from_another_thread_still_wins_the_race_against_a_longer_sleep() {
    let (sender, receiver) = futures_channel::oneshot::channel::<&str>();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        let _ = sender.send("answered");
    });

    let clock = SystemClock::new();
    let before = clock.elapsed();
    let answering = std::pin::pin!(receiver);
    let sleeping = std::pin::pin!(BlockingTimer.sleep(Duration::from_secs(5)));
    let raced = futures_executor::block_on(select(answering, sleeping));

    match raced {
        Either::Left((answer, _)) => {
            assert_eq!(answer.expect("the sender was not dropped"), "answered");
        }
        Either::Right(((), _)) => {
            panic!("the sleep outlasted an answer that arrived inside it");
        }
    }
    assert!(
        clock.elapsed() - before < Duration::from_secs(5),
        "the race was decided by the sleep running out rather than by the answer"
    );
}

/// A waker that counts how often it is used and unparks the test thread.
struct CountingWaker {
    wakes: AtomicUsize,
    thread: std::thread::Thread,
}

impl std::task::Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        self.thread.unpark();
    }
}

/// A sleep is woken once, when its deadline passes, rather than asking to be
/// polled again and again while it waits.
#[test]
fn a_sleep_is_woken_once_when_its_deadline_passes() {
    let counting = Arc::new(CountingWaker {
        wakes: AtomicUsize::new(0),
        thread: std::thread::current(),
    });
    let waker = Waker::from(Arc::clone(&counting));
    let mut context = Context::from_waker(&waker);
    let asked = Duration::from_millis(50);
    let started = Instant::now();
    let bound = started + Duration::from_secs(10);
    let mut sleep = Box::pin(BlockingTimer.sleep(asked));
    let mut polls = 0;
    while sleep.as_mut().poll(&mut context).is_pending() {
        polls += 1;
        while counting.wakes.load(Ordering::SeqCst) < polls {
            let now = Instant::now();
            assert!(now < bound, "the sleep was never woken");
            std::thread::park_timeout(bound - now);
        }
    }

    assert!(started.elapsed() >= asked, "woken before its deadline");
    assert_eq!(polls, 1, "pending once, then ready when woken");
    assert_eq!(counting.wakes.load(Ordering::SeqCst), 1);
}
