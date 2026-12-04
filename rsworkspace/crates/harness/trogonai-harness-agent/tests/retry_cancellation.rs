//! Recovery waits register cancellation independently of the host timer.

use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::task::{ArcWake, waker};
use trogonai_harness_agent::retry_delay::{recovery_deadline, wait_for_recovery_deadline, wait_for_recovery_delay};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::{CancelToken, Timer};

#[derive(Default)]
struct StalledTimer {
    started: AtomicUsize,
    released: AtomicBool,
}

struct SleepGuard<'a>(&'a AtomicBool);

impl Drop for SleepGuard<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl Timer for StalledTimer {
    async fn sleep(&self, _: Duration) {
        self.started.fetch_add(1, Ordering::SeqCst);
        let _guard = SleepGuard(&self.released);
        pending::<()>().await;
    }
}

#[derive(Default)]
struct WakeFlag(AtomicBool);

impl ArcWake for WakeFlag {
    fn wake_by_ref(arc_self: &Arc<Self>) {
        arc_self.0.store(true, Ordering::SeqCst);
    }
}

fn cancellation_releases_wait(
    mut wait: Pin<&mut dyn Future<Output = bool>>,
    cancel: &CancelToken,
    timer: &StalledTimer,
) {
    let flag = Arc::new(WakeFlag::default());
    let task_waker = waker(Arc::clone(&flag));
    let mut context = Context::from_waker(&task_waker);
    assert!(wait.as_mut().poll(&mut context).is_pending());
    assert_eq!(timer.started.load(Ordering::SeqCst), 1);
    flag.0.store(false, Ordering::SeqCst);
    cancel.cancel();
    assert!(
        flag.0.load(Ordering::SeqCst),
        "cancellation must wake recovery without waiting for the host timer"
    );
    assert_eq!(wait.as_mut().poll(&mut context), Poll::Ready(false));
    assert!(timer.released.load(Ordering::SeqCst));
    assert_eq!(timer.started.load(Ordering::SeqCst), 1);
}

#[test]
fn cancellation_wakes_and_releases_a_pending_recovery_delay() {
    let clock = FixedClock::new();
    let timer = StalledTimer::default();
    let cancel = CancelToken::new();
    let mut wait = Box::pin(wait_for_recovery_delay(
        &clock,
        &timer,
        &cancel,
        Duration::from_secs(30),
    ));
    cancellation_releases_wait(wait.as_mut(), &cancel, &timer);
}

#[test]
fn cancellation_wakes_and_releases_a_pending_recovery_deadline() {
    let clock = FixedClock::new();
    let timer = StalledTimer::default();
    let cancel = CancelToken::new();
    let mut wait = Box::pin(wait_for_recovery_deadline(
        &clock,
        &timer,
        &cancel,
        recovery_deadline(&clock, Duration::from_secs(30)),
    ));
    cancellation_releases_wait(wait.as_mut(), &cancel, &timer);
}

#[test]
fn an_already_cancelled_recovery_never_starts_the_timer() {
    let clock = FixedClock::new();
    let timer = StalledTimer::default();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(!futures_executor::block_on(wait_for_recovery_delay(
        &clock,
        &timer,
        &cancel,
        Duration::from_secs(30),
    )));
    assert!(!futures_executor::block_on(wait_for_recovery_deadline(
        &clock,
        &timer,
        &cancel,
        recovery_deadline(&clock, Duration::from_secs(30)),
    )));
    assert_eq!(timer.started.load(Ordering::SeqCst), 0);
}

#[test]
fn recovery_does_not_repeat_a_delay_already_spent_waiting_for_the_scheduler() {
    struct OversleepingTimer {
        clock: FixedClock,
        sleeps: AtomicUsize,
    }

    #[async_trait]
    impl Timer for OversleepingTimer {
        async fn sleep(&self, _: Duration) {
            self.sleeps.fetch_add(1, Ordering::SeqCst);
            self.clock.advance(Duration::from_millis(150));
        }
    }

    let clock = FixedClock::new();
    let timer = OversleepingTimer {
        clock: clock.clone(),
        sleeps: AtomicUsize::new(0),
    };
    assert!(futures_executor::block_on(wait_for_recovery_delay(
        &clock,
        &timer,
        &CancelToken::new(),
        Duration::from_millis(100),
    )));
    assert_eq!(
        timer.sleeps.load(Ordering::SeqCst),
        1,
        "scheduler delay has already satisfied the recovery wait"
    );
}
