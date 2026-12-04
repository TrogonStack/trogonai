//! Waiting out a retry delay without making a stop wait for it.

use std::time::Duration;

use trogonai_harness_host::{CancelToken, Timer};

use crate::constants::CANCEL_QUANTUM;

/// How a recovery delay ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryWait {
    /// The delay passed and nothing asked the turn to stop.
    Elapsed,
    /// The turn was asked to stop, so there is nothing left to try again.
    Stopped,
}

/// Waits out a retry delay, giving up as soon as the turn is stopped.
pub async fn wait_out(timer: &dyn Timer, cancel: &CancelToken, delay: Duration) -> RecoveryWait {
    let mut remaining = delay;
    while !remaining.is_zero() {
        if cancel.is_cancelled() {
            return RecoveryWait::Stopped;
        }
        let quantum = remaining.min(CANCEL_QUANTUM);
        timer.sleep(quantum).await;
        remaining -= quantum;
    }
    if cancel.is_cancelled() {
        RecoveryWait::Stopped
    } else {
        RecoveryWait::Elapsed
    }
}

/// Whether the person has asked the turn to hold where it is.
#[must_use]
pub fn pause_requested(pause: Option<&CancelToken>) -> bool {
    pause.is_some_and(CancelToken::is_cancelled)
}

#[cfg(test)]
mod tests;
