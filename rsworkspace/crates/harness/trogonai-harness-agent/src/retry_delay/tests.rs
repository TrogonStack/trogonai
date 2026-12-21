use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::FixedClock;

use super::*;

/// A timer that records what it was asked to wait for and waits for none of it.
#[derive(Default)]
struct Waits {
    slept: Mutex<Vec<Duration>>,
    cancel_after: Option<(usize, CancelToken)>,
}

#[async_trait]
impl Timer for Waits {
    async fn sleep(&self, duration: Duration) {
        let mut slept = self.slept.lock().expect("the recorded waits are readable");
        slept.push(duration);
        if let Some((after, token)) = &self.cancel_after
            && slept.len() >= *after
        {
            token.cancel();
        }
    }
}

#[test]
fn a_wait_nobody_cut_short_ran_to_its_end() {
    let timer = Waits::default();
    let cancel = CancelToken::new();

    assert!(block_on(wait_for_recovery_delay(
        &FixedClock::new(),
        &timer,
        &cancel,
        Duration::from_millis(60)
    )));
    assert_eq!(
        *timer.slept.lock().expect("the recorded waits are readable"),
        vec![
            Duration::from_millis(25),
            Duration::from_millis(25),
            Duration::from_millis(10)
        ],
        "the wait has to come back to the stop flag between quanta or nobody can stop it"
    );
}

#[test]
fn a_wait_stopped_partway_stops_waiting() {
    let cancel = CancelToken::new();
    let timer = Waits {
        slept: Mutex::default(),
        cancel_after: Some((2, cancel.clone())),
    };

    assert!(!block_on(wait_for_recovery_delay(
        &FixedClock::new(),
        &timer,
        &cancel,
        Duration::from_secs(30)
    )));
    assert_eq!(
        timer.slept.lock().expect("the recorded waits are readable").len(),
        2,
        "a person who stopped the turn should not sit through the rest of the backoff"
    );
}

#[test]
fn a_turn_already_stopped_waits_for_nothing() {
    let timer = Waits::default();
    let cancel = CancelToken::new();
    cancel.cancel();

    assert!(!block_on(wait_for_recovery_delay(
        &FixedClock::new(),
        &timer,
        &cancel,
        Duration::from_secs(30)
    )));
    assert!(timer.slept.lock().expect("the recorded waits are readable").is_empty());
}

#[test]
fn a_stop_during_the_last_quantum_still_counts() {
    let cancel = CancelToken::new();
    let timer = Waits {
        slept: Mutex::default(),
        cancel_after: Some((1, cancel.clone())),
    };

    assert!(
        !block_on(wait_for_recovery_delay(
            &FixedClock::new(),
            &timer,
            &cancel,
            Duration::from_millis(10)
        )),
        "the flag is read after the waiting, so a stop on the last quantum is not missed"
    );
}

#[test]
fn a_backoff_of_nothing_is_over_before_it_starts() {
    let timer = Waits::default();

    assert!(block_on(wait_for_recovery_delay(
        &FixedClock::new(),
        &timer,
        &CancelToken::new(),
        Duration::ZERO
    )));
    assert!(timer.slept.lock().expect("the recorded waits are readable").is_empty());
}
