//! Waiting out a backoff that a person can cut short.

use std::time::Duration;

use futures_util::future::{Either, select};
use trogonai_harness_host::{CancelToken, Clock, Timer};

use crate::constants::POLL_QUANTUM;

/// When a recovery backoff ends, on the host's monotonic clock.
///
/// Read through [`Clock::elapsed`] rather than `std::time::Instant`, which
/// panics on the component target, where the host owns every clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RecoveryDeadline(Duration);

impl RecoveryDeadline {
    /// How much of the backoff is still ahead of `clock`.
    #[must_use]
    pub fn remaining(self, clock: &dyn Clock) -> Duration {
        self.0.saturating_sub(clock.elapsed())
    }
}

/// Absolute time a recovery backoff should end.
#[must_use]
pub fn recovery_deadline(clock: &dyn Clock, delay: Duration) -> RecoveryDeadline {
    RecoveryDeadline(clock.elapsed().saturating_add(delay))
}

/// Waits until `deadline`, and answers whether the wait ran without cancel.
pub async fn wait_for_recovery_deadline(
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
    deadline: RecoveryDeadline,
) -> bool {
    loop {
        if cancel.is_cancelled() {
            return false;
        }
        let remaining = deadline.remaining(clock);
        if remaining.is_zero() {
            break;
        }
        if !wait_quantum(timer, cancel, remaining.min(POLL_QUANTUM)).await {
            return false;
        }
    }
    !cancel.is_cancelled()
}

/// Waits `delay` out, and answers whether the wait ran to its end.
///
/// A stop noticed at any point ends the wait immediately, and a stop asked for
/// during the last quantum still counts: the answer is read after the waiting
/// rather than before it.
///
/// Here the waiting goes through a seam, so a test hands in a timer that returns at once and
/// the code under test is the code that ships.
pub async fn wait_for_recovery_delay(
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
    delay: Duration,
) -> bool {
    let deadline = recovery_deadline(clock, delay);
    let mut remaining = delay;
    while !remaining.is_zero() {
        if cancel.is_cancelled() {
            return false;
        }
        let quantum = remaining.min(POLL_QUANTUM);
        if !wait_quantum(timer, cancel, quantum).await {
            return false;
        }
        remaining = (remaining - quantum).min(deadline.remaining(clock));
    }
    !cancel.is_cancelled()
}

async fn wait_quantum(timer: &dyn Timer, cancel: &CancelToken, duration: Duration) -> bool {
    let cancelled = cancel.cancelled();
    let slept = timer.sleep(duration);
    futures_util::pin_mut!(cancelled, slept);
    matches!(select(cancelled, slept).await, Either::Right(_))
}

#[cfg(test)]
mod tests;
