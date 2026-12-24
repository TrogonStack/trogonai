use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogonai_harness_host::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};

use super::*;

#[derive(Debug, Default)]
struct RecordingTimer {
    slept: Mutex<Vec<Duration>>,
}

impl RecordingTimer {
    fn slept(&self) -> Vec<Duration> {
        self.slept.lock().expect("the recorded sleeps").clone()
    }
}

#[async_trait::async_trait]
impl Timer for RecordingTimer {
    async fn sleep(&self, duration: Duration) {
        self.slept.lock().expect("the recorded sleeps").push(duration);
    }
}

#[derive(Debug)]
struct CancellingTimer {
    cancel: CancelToken,
    after: usize,
    slept: AtomicUsize,
}

#[async_trait::async_trait]
impl Timer for CancellingTimer {
    async fn sleep(&self, _duration: Duration) {
        if self.slept.fetch_add(1, Ordering::SeqCst) + 1 >= self.after {
            self.cancel.cancel();
        }
    }
}

#[test]
fn a_delay_nobody_interrupts_is_waited_out_in_full() {
    let timer = RecordingTimer::default();
    let cancel = CancelToken::new();
    let waited = futures_executor::block_on(wait_out(&timer, &cancel, Duration::from_millis(60)));
    assert_eq!(waited, RecoveryWait::Elapsed);
    assert_eq!(
        timer.slept(),
        vec![
            Duration::from_millis(25),
            Duration::from_millis(25),
            Duration::from_millis(10)
        ]
    );
}

#[test]
fn a_long_delay_still_looks_at_the_stop_every_quantum() {
    let cancel = CancelToken::new();
    let timer = CancellingTimer {
        cancel: cancel.clone(),
        after: 2,
        slept: AtomicUsize::new(0),
    };
    let waited = futures_executor::block_on(wait_out(&timer, &cancel, Duration::from_secs(30)));
    assert_eq!(waited, RecoveryWait::Stopped);
    assert_eq!(timer.slept.load(Ordering::SeqCst), 2);
}

#[test]
fn a_turn_stopped_before_the_wait_never_sleeps() {
    let timer = RecordingTimer::default();
    let cancel = CancelToken::new();
    cancel.cancel();
    let waited = futures_executor::block_on(wait_out(&timer, &cancel, Duration::from_secs(5)));
    assert_eq!(waited, RecoveryWait::Stopped);
    assert!(timer.slept().is_empty());
}

#[test]
fn a_stop_that_lands_after_the_last_quantum_is_still_a_stop() {
    let cancel = CancelToken::new();
    let timer = CancellingTimer {
        cancel: cancel.clone(),
        after: 1,
        slept: AtomicUsize::new(0),
    };
    let waited = futures_executor::block_on(wait_out(&timer, &cancel, Duration::from_millis(10)));
    assert_eq!(waited, RecoveryWait::Stopped);
}

#[test]
fn a_delay_of_nothing_is_over_before_it_starts() {
    let timer = FixedTimer::on(FixedClock::new());
    let cancel = CancelToken::new();
    let waited = futures_executor::block_on(wait_out(&timer, &cancel, Duration::ZERO));
    assert_eq!(waited, RecoveryWait::Elapsed);
    assert_eq!(timer.clock().elapsed(), Duration::ZERO);
}

#[test]
fn a_turn_with_no_pause_to_consult_is_not_paused() {
    assert!(!pause_requested(None));

    let pause = CancelToken::new();
    assert!(!pause_requested(Some(&pause)));
    pause.cancel();
    assert!(pause_requested(Some(&pause)));
}
