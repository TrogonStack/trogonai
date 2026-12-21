//! Running one gateway request under a cancellation and a deadline.

use std::future::Future;
use std::pin::pin;

use futures_util::future::{Either, select};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::Timer;

mod constants;
pub use constants::CANCELLATION_POLL;

/// Why a bounded operation ended without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum BoundedFailureError {
    /// Somebody asked for the request to stop.
    #[error("the request was cancelled")]
    Cancelled,
    /// The request outlasted the window it was given.
    #[error("the request ran out of time")]
    TimedOut,
}

/// The name this type had before it carried the `Error` suffix.
pub type BoundedFailure = BoundedFailureError;

/// Waits until `cancel` is cancelled.
///
/// The flag is a bare atomic with no way to wake a waiter, so it is looked at on a fixed
/// interval; the interval is what bounds how long a cancelled request keeps running, not how
/// long it takes to notice a finished one.
pub async fn cancellation(cancel: &CancelToken, timer: &dyn Timer) {
    while !cancel.is_cancelled() {
        timer.sleep(CANCELLATION_POLL).await;
    }
}

/// Runs `operation`, giving up when `cancelled` or `deadline` resolves first.
///
/// `cancel` is read as well as raced, because a request that finished at the
/// same moment somebody cancelled it is a cancelled request: the caller asked
/// for the work to stop, and handing back the answer anyway would be doing the
/// work they asked to stop.
pub async fn run_bounded<T>(
    cancel: &CancelToken,
    cancelled: impl Future<Output = ()>,
    deadline: impl Future<Output = ()>,
    operation: impl Future<Output = T>,
) -> Result<T, BoundedFailureError> {
    if cancel.is_cancelled() {
        return Err(BoundedFailureError::Cancelled);
    }

    let cancelled = pin!(cancelled);
    let deadline = pin!(deadline);
    let control = select(cancelled, deadline);
    match select(pin!(control), pin!(operation)).await {
        Either::Left((Either::Left(_), _)) => Err(BoundedFailureError::Cancelled),
        Either::Left((Either::Right(_), _)) => Err(timed_out(cancel)),
        Either::Right((value, _)) => match cancel.is_cancelled() {
            true => Err(BoundedFailureError::Cancelled),
            false => Ok(value),
        },
    }
}

fn timed_out(cancel: &CancelToken) -> BoundedFailureError {
    if cancel.is_cancelled() {
        BoundedFailureError::Cancelled
    } else {
        BoundedFailureError::TimedOut
    }
}

#[cfg(test)]
mod tests;
